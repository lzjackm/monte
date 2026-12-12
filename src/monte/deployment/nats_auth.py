"""NATS server authorization config and zero-downtime rollout helpers.

Implements the per-client NATS authorization model and zero-downtime rollout
documented in ``docs/operations/nats-server.md``:

1. ``prepare``: write per-unit credential files (``/etc/monte/nats-<unit>.env``,
   mode 0640) and systemd drop-ins (``/etc/systemd/system/<unit>.d/nats.conf``),
   validate the target ``nats-server.conf`` with ``nats-server -t``, reload
   systemd, and restart units (non-strategies optionally automatically; live
   strategies always safely by hand). ``nats-server`` accepts client
   credentials in ``CONNECT`` and records ``authorized_user`` in
   ``/connz?auth=1`` even before ``authorization`` is enabled.
2. ``verify``: check ``127.0.0.1:8222/connz?auth=1`` to confirm every active
   client is sending its real ``authorized_user`` (none unauthenticated or on a
   temporary ``no_auth_user``).
3. ``enforce``: write ``/etc/nats-server.conf`` with ``authorization { users =
   [...] }`` (no ``no_auth_user``), validate with ``nats-server -t``, run
   ``systemctl reload nats-server`` (SIGHUP keeps all credentialed connections
   open with zero downtime and enforces their permissions immediately), and
   probe that an unauthenticated connection is rejected.
"""

from __future__ import annotations

from dataclasses import dataclass
import json
from pathlib import Path
import secrets
import shlex
import socket
import subprocess
import sys
import tempfile
from typing import Any, Mapping, Sequence
import urllib.parse
import urllib.request

from monte.deployment.services import (
    DeploymentConfig,
    RecorderService,
)

DEFAULT_NATS_HOST = "127.0.0.1"
DEFAULT_NATS_PORT = 4222
DEFAULT_NATS_HTTP = "127.0.0.1:8222"
DEFAULT_MAX_PAYLOAD = "8MB"
DEFAULT_NO_AUTH_USER = "rollout-no-auth"
DEFAULT_NATS_GROUP = "nats"
DEFAULT_ENV_DIR = "/etc/monte"
DEFAULT_SYSTEMD_DIR = "/etc/systemd/system"
NATS_DROPIN_FILENAME = "nats.conf"
BCRYPT_COST = 11
BCRYPT_PREFIXES = ("$2a$", "$2b$", "$2y$")
PASSWORD_ALPHABET = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789"
DEFAULT_PASSWORD_LENGTH = 32

# Maps every non-Databento recorder binary to the lowercase venue token it
# publishes under `md.<venue>.>` (see `crates/venues/src/`).
RECORDER_NATS_VENUES: dict[str, str] = {
    "atlas_recorder": "atlas",
    "binance_recorder": "binance",
    "bitget_recorder": "bitget",
    "bybit_recorder": "bybit",
    "cdc_recorder": "cdc",
    "coinbase_recorder": "coinbase",
    "crystal_recorder": "crystal",
    "gate_recorder": "gate",
    "hellotrade_recorder": "hellotrade",
    "hyperliquid_recorder": "hyperliquid",
    "kraken_recorder": "kraken",
    "kucoin_recorder": "kucoin",
    "extended_recorder": "extended",
    "kuru_recorder": "kuru",
    "kuru2_recorder": "kuru2",
    "aftermath_perps_recorder": "afperps",
    "lighter_recorder": "lighter",
    "okx_recorder": "okx",
    "perpl_recorder": "perpl",
    "polymarket_recorder": "polymarket",
    "pyth_recorder": "pyth",
    "travix_recorder": "travix",
    "univ3_recorder": "univ3",
    "univ4_recorder": "univ4",
    "upbit_recorder": "upbit",
}

# Maps every Databento dataset to the lowercase venue token published on NATS
# (see `crates/venues/src/databento.rs`).
DATABENTO_DATASET_VENUES: dict[str, str] = {
    "EQUS.MINI": "db",
    "XNAS.BASIC": "xnas",
    "XNAS.ITCH": "xnas",
    "ARCX.PILLAR": "arcx",
    "BATS.PITCH": "bats",
    "XNYS.PILLAR": "xnys",
    "IEXG.TOPS": "iexg",
    "EDGX.PITCH": "edgx",
}

DEFAULT_VIEWER_CONTROL_SUBJECT = "strategy.*.control"
DEFAULT_VIEWER_SUBSCRIBE_SUBJECTS = (
    "md.>",
    "strategy.*.status",
    "strategy.*.log",
    "_INBOX.live_viewer.>",
)
DEV_READONLY_USER = "dev-readonly"
DEV_READONLY_SUBSCRIBE_SUBJECTS = (
    "md.>",
    "strategy.*.status",
    "strategy.*.log",
)


@dataclass(frozen=True)
class StrategyAuthSpec:
    """One strategy unit's NATS authorization identity and subjects."""

    strategy_id: str
    unit_name: str
    status_subject: str | None = None
    control_subject: str | None = None
    has_cli_nats_url: bool = False

    def __post_init__(self) -> None:
        if not self.strategy_id.strip():
            raise ValueError("strategy_id must be non-empty")
        if not self.unit_name.endswith(".service"):
            raise ValueError(
                f"strategy unit_name must end with '.service': {self.unit_name!r}"
            )

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> "StrategyAuthSpec":
        strategy_id = data.get("strategy_id")
        unit_name = data.get("unit_name")
        if not isinstance(strategy_id, str) or not strategy_id.strip():
            raise ValueError("strategy spec requires non-empty string 'strategy_id'")
        if not isinstance(unit_name, str) or not unit_name.strip():
            raise ValueError("strategy spec requires non-empty string 'unit_name'")
        status_subject = data.get("status_subject")
        control_subject = data.get("control_subject")
        if status_subject is not None and not isinstance(status_subject, str):
            raise ValueError("strategy spec 'status_subject' must be a string")
        if control_subject is not None and not isinstance(control_subject, str):
            raise ValueError("strategy spec 'control_subject' must be a string")
        return cls(
            strategy_id=strategy_id.strip(),
            unit_name=unit_name.strip(),
            status_subject=status_subject.strip() if status_subject else None,
            control_subject=control_subject.strip() if control_subject else None,
        )


@dataclass(frozen=True)
class NatsUserSpec:
    """One NATS client user, its permissions, and optional systemd unit."""

    user: str
    publish: tuple[str, ...] = ()
    publish_deny: tuple[str, ...] = ()
    subscribe: tuple[str, ...] = ()
    subscribe_deny: tuple[str, ...] = ()
    allow_responses: bool = False
    unit: str | None = None
    env_var: str | None = None


@dataclass(frozen=True)
class ConnzConnection:
    cid: int
    name: str
    authorized_user: str | None


@dataclass(frozen=True)
class ConnzAuthReport:
    authenticated: tuple[ConnzConnection, ...]
    unauthenticated: tuple[ConnzConnection, ...]
    no_auth_user: str

    @property
    def ok(self) -> bool:
        return len(self.unauthenticated) == 0

    def to_dict(self) -> dict[str, Any]:
        return {
            "ok": self.ok,
            "no_auth_user": self.no_auth_user,
            "authenticated_count": len(self.authenticated),
            "unauthenticated_count": len(self.unauthenticated),
            "authenticated": [
                {"cid": c.cid, "name": c.name, "authorized_user": c.authorized_user}
                for c in self.authenticated
            ],
            "unauthenticated": [
                {"cid": c.cid, "name": c.name, "authorized_user": c.authorized_user}
                for c in self.unauthenticated
            ],
        }


def subject_token(value: str) -> str:
    """Mirror of ``crates/core/src/strategy_subjects.rs::subject_token``.

    Lowercases ``value`` and collapses each run of non-ASCII-alphanumeric
    characters into a single ``_``, trimming leading and trailing ``_``.
    Returns ``"default"`` if empty.
    """
    out: list[str] = []
    last_was_sep = False
    for ch in value.lower():
        if ch.isascii() and ch.isalnum():
            out.append(ch)
            last_was_sep = False
        elif not last_was_sep:
            out.append("_")
            last_was_sep = True
    token = "".join(out).strip("_")
    return token or "default"


def recorder_nats_venue(service: RecorderService) -> str:
    """Return the lowercase NATS ``md.<venue>.>`` token for a recorder."""
    if service.binary == "databento_recorder":
        dataset = (service.extra_env or {}).get("DATABENTO_DATASET", "EQUS.MINI")
        venue = DATABENTO_DATASET_VENUES.get(dataset)
        if venue is None:
            raise ValueError(
                f"recorder {service.name}: unknown DATABENTO_DATASET {dataset!r} "
                "for NATS authorization"
            )
        return venue
    venue = RECORDER_NATS_VENUES.get(service.binary)
    if venue is None:
        raise ValueError(
            f"recorder {service.name}: unknown recorder binary {service.binary!r} "
            "for NATS authorization; add it to RECORDER_NATS_VENUES"
        )
    return venue


def users_for_deployment(
    config: DeploymentConfig,
    strategies: Sequence[StrategyAuthSpec] = (),
    *,
    include_dev_readonly: bool = False,
) -> list[NatsUserSpec]:
    """Build per-unit NATS user specs for recorders, strategies, and LiveViewer."""
    users: list[NatsUserSpec] = []
    extra_viewer_publish: list[str] = []
    extra_viewer_subscribe: list[str] = []

    for service in config.recorders:
        venue = recorder_nats_venue(service)
        users.append(
            NatsUserSpec(
                user=f"recorder-{service.name}",
                unit=service.unit_name,
                env_var="MARKET_DATA_NATS_URL",
                publish=(f"md.{venue}.>",),
                subscribe_deny=(">",),
            )
        )

    for strategy in strategies:
        token = subject_token(strategy.strategy_id)
        default_status = f"strategy.{token}.status"
        default_log = f"strategy.{token}.log"
        default_control = f"strategy.{token}.control"
        status_subject = strategy.status_subject or default_status
        control_subject = strategy.control_subject or default_control

        if strategy.status_subject and strategy.status_subject != default_status:
            if strategy.status_subject not in extra_viewer_subscribe:
                extra_viewer_subscribe.append(strategy.status_subject)
        if strategy.control_subject and strategy.control_subject != default_control:
            if strategy.control_subject not in extra_viewer_publish:
                extra_viewer_publish.append(strategy.control_subject)

        publish_subjects = tuple(dict.fromkeys((status_subject, default_log)))
        users.append(
            NatsUserSpec(
                user=f"strategy-{token}",
                unit=strategy.unit_name,
                env_var="NATS_URL",
                publish=publish_subjects,
                subscribe=("md.>", control_subject),
                allow_responses=True,
            )
        )

    if config.viewer_service.enabled:
        viewer_publish = tuple(
            dict.fromkeys((DEFAULT_VIEWER_CONTROL_SUBJECT, *extra_viewer_publish))
        )
        viewer_subscribe = tuple(
            dict.fromkeys(
                (*DEFAULT_VIEWER_SUBSCRIBE_SUBJECTS, *extra_viewer_subscribe)
            )
        )
        users.append(
            NatsUserSpec(
                user="live-viewer",
                unit=config.viewer_service.unit_name,
                env_var="NATS_URL",
                publish=viewer_publish,
                subscribe=viewer_subscribe,
            )
        )

    if include_dev_readonly:
        readonly_subscribe = tuple(
            dict.fromkeys((*DEV_READONLY_SUBSCRIBE_SUBJECTS, *extra_viewer_subscribe))
        )
        users.append(
            NatsUserSpec(
                user=DEV_READONLY_USER,
                unit=None,
                env_var="NATS_URL",
                publish=(),
                publish_deny=(">",),
                subscribe=readonly_subscribe,
            )
        )

    seen_users: set[str] = set()
    seen_units: set[str] = set()
    for spec in users:
        if spec.user in seen_users:
            raise ValueError(f"duplicate NATS user {spec.user!r}")
        seen_users.add(spec.user)
        if spec.unit is not None:
            if spec.unit in seen_units:
                raise ValueError(f"duplicate systemd unit {spec.unit!r}")
            seen_units.add(spec.unit)

    return users


def generate_password(length: int = DEFAULT_PASSWORD_LENGTH) -> str:
    """Generate a cryptographically random URL-safe password."""
    if length < 16:
        raise ValueError("password length must be at least 16 characters")
    return "".join(secrets.choice(PASSWORD_ALPHABET) for _ in range(length))


def is_bcrypt_hash(value: str) -> bool:
    return any(value.startswith(prefix) for prefix in BCRYPT_PREFIXES) and len(value) >= 59


def hash_password(password: str, cost: int = BCRYPT_COST) -> str:
    """Bcrypt-hash ``password`` for ``/etc/nats-server.conf``."""
    try:
        import bcrypt  # type: ignore[import-not-found]
    except ImportError:
        bcrypt = None

    if bcrypt is not None:
        hashed = bcrypt.hashpw(
            password.encode("utf-8"), bcrypt.gensalt(rounds=cost)
        ).decode("ascii")
        if not is_bcrypt_hash(hashed):
            raise RuntimeError("bcrypt produced an unexpected hash format")
        return hashed

    if Path("/usr/bin/python3").is_file() and Path(sys.executable).resolve() != Path("/usr/bin/python3").resolve():
        proc = subprocess.run(
            [
                "/usr/bin/python3",
                "-c",
                "import bcrypt, sys; pw = sys.stdin.read().rstrip('\\n').encode('utf-8'); "
                f"print(bcrypt.hashpw(pw, bcrypt.gensalt(rounds={int(cost)})).decode('ascii'))",
            ],
            input=password + "\n",
            text=True,
            capture_output=True,
            check=False,
        )
        if proc.returncode == 0 and is_bcrypt_hash(proc.stdout.strip()):
            return proc.stdout.strip()

    try:
        proc = subprocess.run(
            ["mkpasswd", "-m", "bcrypt", f"--rounds={cost}", "--stdin"],
            input=password + "\n",
            text=True,
            capture_output=True,
            check=True,
        )
    except FileNotFoundError as exc:
        raise RuntimeError(
            "No bcrypt implementation found. Install python3-bcrypt "
            "(apt-get install -y python3-bcrypt) or whois (for mkpasswd)."
        ) from exc
    hashed = proc.stdout.strip()
    if not is_bcrypt_hash(hashed):
        raise RuntimeError("mkpasswd produced an unexpected hash format")
    return hashed


def format_nats_url(
    user: str,
    password: str,
    *,
    host: str = DEFAULT_NATS_HOST,
    port: int = DEFAULT_NATS_PORT,
) -> str:
    """Format a NATS URL with percent-encoded credentials."""
    encoded_user = urllib.parse.quote(user, safe="")
    encoded_password = urllib.parse.quote(password, safe="")
    return f"nats://{encoded_user}:{encoded_password}@{host}:{port}"


def unit_stem(unit_name: str) -> str:
    if unit_name.endswith(".service"):
        return unit_name[: -len(".service")]
    return unit_name


def unit_env_path(unit_name: str, env_dir: str = DEFAULT_ENV_DIR) -> str:
    return f"{env_dir.rstrip('/')}/nats-{unit_stem(unit_name)}.env"


def user_env_path(spec: NatsUserSpec, env_dir: str = DEFAULT_ENV_DIR) -> str:
    if spec.unit is not None:
        return unit_env_path(spec.unit, env_dir)
    return f"{env_dir.rstrip('/')}/nats-{spec.user}.env"


def unit_dropin_path(unit_name: str, systemd_dir: str = DEFAULT_SYSTEMD_DIR) -> str:
    return f"{systemd_dir.rstrip('/')}/{unit_name}.d/{NATS_DROPIN_FILENAME}"


def render_unit_env_file(
    spec: NatsUserSpec,
    password: str,
    *,
    host: str = DEFAULT_NATS_HOST,
    port: int = DEFAULT_NATS_PORT,
) -> str:
    if not spec.env_var:
        raise ValueError(f"user {spec.user!r} has no env_var")
    url = format_nats_url(spec.user, password, host=host, port=port)
    return f"{spec.env_var}={url}\n"


def render_unit_dropin(unit_name: str, *, env_dir: str = DEFAULT_ENV_DIR) -> str:
    return f"[Service]\nEnvironmentFile={unit_env_path(unit_name, env_dir)}\n"


def parse_env_file_password(
    env_text: str, env_var: str, expected_user: str
) -> str | None:
    """Extract an existing password for ``expected_user`` from an env file."""
    for raw_line in env_text.splitlines():
        line = raw_line.strip()
        if not line or line.startswith("#") or "=" not in line:
            continue
        key, value = line.split("=", 1)
        if key.strip() != env_var:
            continue
        value = value.strip()
        if not value.startswith(("nats://", "tcp://")):
            return None
        parsed = urllib.parse.urlsplit(value)
        if parsed.username is None or parsed.password is None:
            return None
        if urllib.parse.unquote(parsed.username) != expected_user:
            return None
        return urllib.parse.unquote(parsed.password)
    return None


def _nats_quote(value: str) -> str:
    escaped = value.replace("\\", "\\\\").replace('"', '\\"')
    return f'"{escaped}"'


def _format_subject_list(subjects: Sequence[str]) -> str:
    return "[" + ", ".join(_nats_quote(subject) for subject in subjects) + "]"


def render_nats_server_conf(
    users: Sequence[NatsUserSpec],
    password_hashes: Mapping[str, str],
    *,
    host: str = DEFAULT_NATS_HOST,
    port: int = DEFAULT_NATS_PORT,
    max_payload: str = DEFAULT_MAX_PAYLOAD,
    http: str = DEFAULT_NATS_HTTP,
    include_no_auth_user: bool = False,
    no_auth_user: str = DEFAULT_NO_AUTH_USER,
) -> str:
    """Render ``/etc/nats-server.conf`` with an ``authorization`` block."""
    if not users:
        raise ValueError("at least one NATS user is required")

    lines = [
        f"host: {host}",
        f"port: {port}",
        f"max_payload: {max_payload}",
        f"http: {http}",
    ]
    if include_no_auth_user:
        if any(spec.user == no_auth_user for spec in users):
            raise ValueError(
                f"no_auth_user {no_auth_user!r} collides with a configured user"
            )
        lines.append(f"no_auth_user: {_nats_quote(no_auth_user)}")
    lines.extend(
        [
            "",
            "authorization {",
            "  users = [",
        ]
    )

    if include_no_auth_user:
        lines.extend(
            [
                "    {",
                f"      user: {_nats_quote(no_auth_user)}",
                "      permissions: {",
                '        publish: [">"]',
                '        subscribe: [">"]',
                "      }",
                "    }",
            ]
        )

    for spec in users:
        pw_hash = password_hashes.get(spec.user)
        if not pw_hash or not is_bcrypt_hash(pw_hash):
            raise ValueError(
                f"user {spec.user!r} requires a valid bcrypt password hash"
            )
        lines.append("    {")
        lines.append(f"      user: {_nats_quote(spec.user)}")
        lines.append(f"      password: {_nats_quote(pw_hash)}")
        lines.append("      permissions: {")
        if spec.publish_deny:
            if len(spec.publish_deny) == 1:
                deny_expr = _nats_quote(spec.publish_deny[0])
            else:
                deny_expr = _format_subject_list(spec.publish_deny)
            lines.append(f"        publish: {{ deny: {deny_expr} }}")
        elif spec.publish:
            lines.append(f"        publish: {_format_subject_list(spec.publish)}")
        else:
            lines.append('        publish: { deny: ">" }')
        if spec.subscribe_deny:
            if len(spec.subscribe_deny) == 1:
                deny_expr = _nats_quote(spec.subscribe_deny[0])
            else:
                deny_expr = _format_subject_list(spec.subscribe_deny)
            lines.append(f"        subscribe: {{ deny: {deny_expr} }}")
        elif spec.subscribe:
            lines.append(
                f"        subscribe: {_format_subject_list(spec.subscribe)}"
            )
        else:
            lines.append('        subscribe: { deny: ">" }')
        if spec.allow_responses:
            lines.append("        allow_responses: true")
        lines.append("      }")
        lines.append("    }")

    lines.append("  ]")
    lines.append("}")
    lines.append("")
    return "\n".join(lines)


def check_connz_auth(
    connz: Mapping[str, Any],
    *,
    no_auth_user: str = DEFAULT_NO_AUTH_USER,
) -> ConnzAuthReport:
    """Classify ``/connz?auth=1`` connections into authenticated vs unauthenticated."""
    connections = connz.get("connections")
    if connections is None:
        connections = []
    if not isinstance(connections, list):
        raise ValueError("connz payload 'connections' must be a list")

    authenticated: list[ConnzConnection] = []
    unauthenticated: list[ConnzConnection] = []
    for entry in connections:
        if not isinstance(entry, Mapping):
            continue
        cid = int(entry.get("cid", 0))
        name = str(entry.get("name", ""))
        raw_user = entry.get("authorized_user")
        auth_user = str(raw_user) if isinstance(raw_user, str) and raw_user else None
        conn = ConnzConnection(cid=cid, name=name, authorized_user=auth_user)
        if auth_user is None or auth_user == no_auth_user:
            unauthenticated.append(conn)
        else:
            authenticated.append(conn)

    return ConnzAuthReport(
        authenticated=tuple(authenticated),
        unauthenticated=tuple(unauthenticated),
        no_auth_user=no_auth_user,
    )


def fetch_connz(http_addr: str = DEFAULT_NATS_HTTP, timeout: float = 5.0) -> dict[str, Any]:
    """Fetch ``/connz?auth=1`` from the local NATS monitoring endpoint."""
    base = http_addr if http_addr.startswith(("http://", "https://")) else f"http://{http_addr}"
    url = f"{base.rstrip('/')}/connz?auth=1"
    with urllib.request.urlopen(url, timeout=timeout) as response:
        payload = json.loads(response.read().decode("utf-8"))
    if not isinstance(payload, dict):
        raise ValueError(f"unexpected /connz response type: {type(payload).__name__}")
    return payload


def probe_unauthenticated_rejected(
    host: str = DEFAULT_NATS_HOST,
    port: int = DEFAULT_NATS_PORT,
    timeout: float = 3.0,
) -> tuple[bool, str]:
    """Verify that an unauthenticated NATS client is rejected with Authorization Violation."""
    with socket.create_connection((host, port), timeout=timeout) as sock:
        sock.settimeout(timeout)
        reader = sock.makefile("rb")
        info_line = reader.readline().decode("utf-8", errors="replace").strip()
        if not info_line.startswith("INFO "):
            return False, f"unexpected greeting from NATS: {info_line!r}"
        sock.sendall(
            b'CONNECT {"verbose":false,"pedantic":false,"name":"monte-auth-probe"}\r\nPING\r\n'
        )
        reply = reader.readline().decode("utf-8", errors="replace").strip()
        if reply.startswith("-ERR") and "Authorization Violation" in reply:
            return True, reply
        return False, reply or "<eof>"


def discover_strategy_units(
    systemd_dir: str | Path = DEFAULT_SYSTEMD_DIR,
) -> list[StrategyAuthSpec]:
    """Discover ``monte-strategy-*.service`` units and parse their subjects."""
    root = Path(systemd_dir)
    if not root.is_dir():
        return []
    specs: list[StrategyAuthSpec] = []
    for unit_path in sorted(root.glob("monte-strategy-*.service")):
        spec = _parse_strategy_unit(unit_path)
        if spec is not None:
            specs.append(spec)
    return specs


def _unfold_systemd_lines(text: str) -> list[str]:
    """Join systemd backslash-continued lines."""
    lines: list[str] = []
    buf = ""
    for raw in text.splitlines():
        stripped = raw.rstrip()
        if stripped.endswith("\\"):
            buf += stripped[:-1] + " "
        else:
            lines.append(buf + stripped)
            buf = ""
    if buf:
        lines.append(buf)
    return lines


def _extract_flag_value(tokens: Sequence[str], idx: int, flag: str) -> tuple[str | None, int]:
    tok = tokens[idx]
    if tok == flag and idx + 1 < len(tokens):
        return tokens[idx + 1], idx + 2
    prefix = f"{flag}="
    if tok.startswith(prefix):
        return tok[len(prefix) :], idx + 1
    return None, idx


def _read_strategy_id_from_json(path_str: str | None) -> str | None:
    if not path_str:
        return None
    path = Path(path_str)
    if not path.is_file():
        return None
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError):
        return None
    if isinstance(data, dict):
        raw = data.get("strategy_id")
        if isinstance(raw, str) and raw.strip():
            return raw.strip()
    return None


def _parse_strategy_unit(unit_path: Path) -> StrategyAuthSpec | None:
    text = unit_path.read_text(encoding="utf-8")
    exec_start: str | None = None
    for line in _unfold_systemd_lines(text):
        stripped = line.strip()
        if stripped.startswith("ExecStart="):
            exec_start = stripped[len("ExecStart=") :].strip()
    if not exec_start:
        return None
    tokens = shlex.split(exec_start)
    config_json_path: str | None = None
    strategy_json_path: str | None = None
    status_subject: str | None = None
    control_subject: str | None = None
    has_cli_nats_url = False

    idx = 0
    while idx < len(tokens):
        tok = tokens[idx]
        val, next_idx = _extract_flag_value(tokens, idx, "--config")
        if val is not None:
            config_json_path = val
            idx = next_idx
            continue
        for flag in ("--strategy", "--strategy-json"):
            val, next_idx = _extract_flag_value(tokens, idx, flag)
            if val is not None:
                strategy_json_path = val
                idx = next_idx
                break
        else:
            val, next_idx = _extract_flag_value(tokens, idx, "--strategy-status-subject")
            if val is not None:
                status_subject = val
                idx = next_idx
                continue
            val, next_idx = _extract_flag_value(tokens, idx, "--strategy-control-subject")
            if val is not None:
                control_subject = val
                idx = next_idx
                continue
            if tok in ("--nats-url", "--nats-addr") or tok.startswith(
                ("--nats-url=", "--nats-addr=")
            ):
                has_cli_nats_url = True
            idx += 1

    # Matches `crates/runtime/src/bot/mod.rs::strategy_id_for_config`:
    # `strategy_id` comes from `--config <RUNTIME_JSON>` (never `--prod-strategy-id`).
    strategy_id = _read_strategy_id_from_json(config_json_path) or _read_strategy_id_from_json(
        strategy_json_path
    )
    if not strategy_id:
        raise ValueError(
            f"{unit_path.name}: could not read strategy_id from --config "
            f"{config_json_path!r}; pass --strategy {unit_path.name}:<STRATEGY_ID> explicitly"
        )

    return StrategyAuthSpec(
        strategy_id=strategy_id,
        unit_name=unit_path.name,
        status_subject=status_subject,
        control_subject=control_subject,
        has_cli_nats_url=has_cli_nats_url,
    )


def validate_nats_conf(conf_text: str, *, nats_bin: str = "nats-server") -> None:
    """Validate a NATS config with ``nats-server -t`` before installing/reloading."""
    with tempfile.NamedTemporaryFile(
        mode="w", suffix=".conf", encoding="utf-8", delete=False
    ) as tmp:
        tmp.write(conf_text)
        tmp_path = Path(tmp.name)
    try:
        proc = subprocess.run(
            [nats_bin, "-t", "-c", str(tmp_path)],
            text=True,
            capture_output=True,
            check=False,
        )
        if proc.returncode != 0:
            detail = (proc.stderr or proc.stdout).strip()
            raise RuntimeError(f"nats-server config validation failed: {detail}")
    finally:
        tmp_path.unlink(missing_ok=True)

