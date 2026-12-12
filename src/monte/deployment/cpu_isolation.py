"""Cores kept for busy-polling threads, one thread to a core.

A busy-polling thread, a recorder's feed thread (`MARKET_DATA_BUSY_POLL`) or
a strategy's live loop (`--busy-poll`), spins on its core all the time, and
gains nothing if anything else runs there. `cpu_isolation` in a host's
services config names the isolated cores, and the generator gives each to one
owner and keeps everything else off them:

- **`system.slice`, `user.slice` and `init.scope` run on the shared cores**,
  through drop-ins. That is every unit, SSH session, and build, and PID 1.
- **Each owner's unit runs in `monte-isolated.slice`**, beside
  `system.slice`, on the shared cores and its own. It has to leave
  `system.slice`: a unit inherits its slice's CPUs, so under `system.slice` it
  could not pin to its core (the kernel refuses the affinity with `EINVAL`).
  Its other threads move to the shared cores themselves (the recorder's do as
  they start; the bot's after `--pin-cpu`).
- **A recorder owns a core with `busy_poll_cpu`**, which also sets
  `MARKET_DATA_BUSY_POLL` and `MARKET_DATA_PIN_CPU` on its unit. A strategy
  unit, written by hand, owns one under `strategies`, which gets it a
  drop-in; its unit still needs `--busy-poll --pin-cpu N` itself.

Without `cpu_isolation` the slice drop-ins are written empty, which lifts any
earlier limit. Removing a strategy from `strategies` does not remove its
drop-in from the host: delete `/etc/systemd/system/<unit>.d/cpu-isolation.conf`
by hand.
"""
from __future__ import annotations

from dataclasses import dataclass
import re
import shlex
from pathlib import Path
from typing import TYPE_CHECKING, Any

if TYPE_CHECKING:
    from .services import DeploymentConfig, RecorderService

SLICE = "monte-isolated.slice"
DROPIN_FILE_NAME = "cpu-isolation.conf"
# Drop-in directories under /etc/systemd/system for what runs on the shared
# cores, with their sections.
SHARED_DROPINS: tuple[tuple[str, str], ...] = (
    ("system.slice.d", "Slice"),
    ("user.slice.d", "Slice"),
    ("init.scope.d", "Scope"),
)
# The recorders whose feed thread can busy poll: see
# `crates/market_data/src/feed_thread.rs`.
BUSY_POLL_RECORDERS = frozenset(
    {
        "atlas_recorder",
        "binance_recorder",
        "bitget_recorder",
        "bybit_recorder",
        "cdc_recorder",
        "coinbase_recorder",
        "gate_recorder",
        "hellotrade_recorder",
        "hyperliquid_recorder",
        "extended_recorder",
        "kraken_recorder",
        "kucoin_recorder",
        "lighter_recorder",
        "okx_recorder",
        "polymarket_recorder",
        "travix_recorder",
        "upbit_recorder",
    }
)
# Set from `busy_poll_cpu`, so never in a recorder's `extra_env`.
OWNED_RECORDER_ENV = ("MARKET_DATA_BUSY_POLL", "MARKET_DATA_PIN_CPU")
STRATEGY_UNIT = re.compile(r"monte-strategy-[A-Za-z0-9][A-Za-z0-9._-]*\.service")


@dataclass(frozen=True)
class CpuIsolation:
    # The host's CPUs, 0 to `cpu_count - 1`; checked against the host when
    # the services are installed.
    cpu_count: int | None = None
    isolated_cpus: tuple[int, ...] = ()
    # Hand-written strategy units and the isolated core each spins on.
    strategies: tuple[tuple[str, int], ...] = ()

    @property
    def enabled(self) -> bool:
        return bool(self.isolated_cpus)

    def shared_cpus(self) -> list[int]:
        isolated = set(self.isolated_cpus)
        return [cpu for cpu in range(self.cpu_count or 0) if cpu not in isolated]

    @classmethod
    def from_dict(cls, data: Any) -> "CpuIsolation":
        if data is None:
            return cls()
        if not isinstance(data, dict):
            raise ValueError("cpu_isolation must be an object")
        unknown = set(data) - {"cpu_count", "isolated_cpus", "strategies"}
        if unknown:
            raise ValueError(f"cpu_isolation: unknown keys {sorted(unknown)}")
        cpu_count = data.get("cpu_count")
        if not _is_cpu(cpu_count):
            raise ValueError("cpu_isolation.cpu_count must be a whole number")
        isolated = data.get("isolated_cpus")
        if not isinstance(isolated, list) or not all(_is_cpu(cpu) for cpu in isolated):
            raise ValueError("cpu_isolation.isolated_cpus must be a list of CPU numbers")
        strategies = data.get("strategies", {})
        if not isinstance(strategies, dict) or not all(
            isinstance(unit, str) and _is_cpu(cpu) for unit, cpu in strategies.items()
        ):
            raise ValueError(
                "cpu_isolation.strategies must map strategy unit names to CPU numbers"
            )
        return cls(
            cpu_count=cpu_count,
            isolated_cpus=tuple(isolated),
            strategies=tuple(sorted(strategies.items())),
        )


def parse_busy_poll_cpu(name: str, value: Any) -> int | None:
    if value is None:
        return None
    if not _is_cpu(value):
        raise ValueError(f"recorder {name}: busy_poll_cpu must be a CPU number")
    return value


def _is_cpu(value: Any) -> bool:
    return isinstance(value, int) and not isinstance(value, bool) and value >= 0


def cpu_list(cpus: list[int] | tuple[int, ...]) -> str:
    """`cpus` as systemd and the kernel write a CPU list: `0-5,7`."""
    ranges: list[str] = []
    ordered = sorted(set(cpus))
    start = None
    for index, cpu in enumerate(ordered):
        if start is None:
            start = cpu
        if index + 1 == len(ordered) or ordered[index + 1] != cpu + 1:
            ranges.append(str(start) if start == cpu else f"{start}-{cpu}")
            start = None
    return ",".join(ranges)


def errors(config: "DeploymentConfig") -> list[str]:
    isolation = config.cpu_isolation
    found: list[str] = []
    for service in config.recorders:
        for key in OWNED_RECORDER_ENV:
            if key in (service.extra_env or {}):
                found.append(
                    f"recorder {service.name} sets {key}; give it busy_poll_cpu, "
                    "which sets it and isolates the core"
                )
    owners: list[tuple[str, int]] = [
        (f"recorder {service.name}", service.busy_poll_cpu)
        for service in config.recorders
        if service.busy_poll_cpu is not None
    ]
    for service in config.recorders:
        if service.busy_poll_cpu is not None and service.binary not in BUSY_POLL_RECORDERS:
            found.append(f"recorder {service.name}: {service.binary} cannot busy poll")
    owners.extend((f"strategy {unit}", cpu) for unit, cpu in isolation.strategies)
    for unit, _ in isolation.strategies:
        if not STRATEGY_UNIT.fullmatch(unit):
            found.append(
                f"cpu_isolation.strategies: {unit!r} is not a strategy unit "
                "(monte-strategy-*.service)"
            )
    if not isolation.enabled:
        if owners:
            found.append(
                "busy_poll_cpu and cpu_isolation.strategies need cpu_isolation."
                "isolated_cpus, so nothing else runs on the core"
            )
        return found
    cpu_count = isolation.cpu_count or 0
    isolated = set(isolation.isolated_cpus)
    if len(isolated) != len(isolation.isolated_cpus):
        found.append("cpu_isolation.isolated_cpus lists a CPU twice")
    for cpu in sorted(isolated):
        if cpu >= cpu_count:
            found.append(f"cpu_isolation: CPU {cpu} is not below cpu_count {cpu_count}")
    if not isolation.shared_cpus():
        found.append("cpu_isolation leaves no shared CPU for everything else")
    by_cpu: dict[int, list[str]] = {}
    for owner, cpu in owners:
        by_cpu.setdefault(cpu, []).append(owner)
        if cpu not in isolated:
            found.append(f"{owner}: CPU {cpu} is not in cpu_isolation.isolated_cpus")
    for cpu, names in sorted(by_cpu.items()):
        if len(names) > 1:
            found.append(f"CPU {cpu} is given to more than one: {', '.join(names)}")
    # An isolated core with no owner sits idle, which is what a spinning
    # thread's SMT sibling should do.
    return found


def owner_lines(config: "DeploymentConfig", cpu: int) -> list[str]:
    """The `[Service]` lines that run a unit in the isolated slice, on the
    shared CPUs and `cpu`."""
    return [
        f"Slice={SLICE}",
        f"AllowedCPUs={cpu_list([*config.cpu_isolation.shared_cpus(), cpu])}",
    ]


def recorder_lines(config: "DeploymentConfig", service: "RecorderService") -> list[str]:
    """A recorder unit's busy polling, pin, and slice, if it has a core."""
    cpu = service.busy_poll_cpu
    if cpu is None or not config.cpu_isolation.enabled:
        return []
    return [
        "Environment=MARKET_DATA_BUSY_POLL=1",
        f"Environment=MARKET_DATA_PIN_CPU={cpu}",
        *owner_lines(config, cpu),
    ]


def dropin_dirs(config: "DeploymentConfig") -> list[str]:
    """Every drop-in directory this writes, under /etc/systemd/system."""
    return [
        *(directory for directory, _ in SHARED_DROPINS),
        *(f"{unit}.d" for unit, _ in config.cpu_isolation.strategies),
    ]


def write_dropins(config: "DeploymentConfig", systemd_dir: Path) -> list[Path]:
    isolation = config.cpu_isolation
    # Empty lifts an earlier limit.
    shared = cpu_list(isolation.shared_cpus()) if isolation.enabled else ""
    contents = {
        directory: f"[{section}]\nAllowedCPUs={shared}\n"
        for directory, section in SHARED_DROPINS
    }
    for unit, cpu in isolation.strategies:
        contents[f"{unit}.d"] = "[Service]\n" + "".join(
            f"{line}\n" for line in owner_lines(config, cpu)
        )
    written = []
    for directory, text in contents.items():
        path = systemd_dir / directory / DROPIN_FILE_NAME
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")
        written.append(path)
    return written


def host_check_command(config: "DeploymentConfig") -> str | None:
    """Fail the install unless the host has the CPUs the config names; run
    before anything is installed."""
    isolation = config.cpu_isolation
    if not isolation.enabled:
        return None
    count = int(isolation.cpu_count or 0)
    message = shlex.quote(
        f"cpu_isolation.cpu_count is {count}, but this host has a different "
        "number of CPUs; fix the services config"
    )
    return f'[ "$(nproc --all)" = {count} ] || {{ echo {message} >&2; exit 1; }}'


def install_commands(config: "DeploymentConfig", become: str, bundle_dir: str) -> list[str]:
    """Install the drop-ins, before the reload that applies the slices' CPUs
    to running units."""
    return [
        f"{become}install -D -m 0644 {bundle_dir}/systemd/{shlex.quote(directory)}/"
        f"{DROPIN_FILE_NAME} /etc/systemd/system/{shlex.quote(directory)}/{DROPIN_FILE_NAME}"
        for directory in dropin_dirs(config)
    ]
