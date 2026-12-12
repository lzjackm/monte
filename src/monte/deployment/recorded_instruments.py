"""The instruments each recorder unit records.

Each recorder entry in the production services config lists its recorded
instruments under ``instruments``. There is no "everything": every unit lists
what it records. Generation writes each list to the unit's own JSON file,
``{"instruments": [...]}``, and the unit points the recorder at it through
``MARKET_DATA_RECORDED_INSTRUMENTS``. The recorder refuses to start without
it, so the choice is always explicit and local to the host.

Every recorder resolves its own market definitions, so each lists the
venue's native IDs and names the market itself: Hyperliquid takes
``{"coin": "xyz:ANT"}``, Lighter ``{"market_index": 91}``, ATLAS
``{"market_id": 4294967297}``, Kuru, KURU2, and
Crystal ``{"market_address": "0x..."}``, Perpl ``{"market_id": 10}``,
Uniswap v3 ``{"chain_id": 143, "pool_address": "0x..."}``, Uniswap v4 the
pool ID and the key it hashes from (``chain_id``, ``pool_id``, ``currency0``,
``currency1``, ``fee``, ``tick_spacing``, ``hooks``), and Binance and Bybit,
whose symbols repeat across spot and perpetuals, ``{"category": "spot",
"symbol": "BTCUSDT"}``. An instrument ID
is never an entry, and a recorder not in ``NATIVE_ID_RECORDERS`` lists
nothing until its entry shape is added there.
"""

from __future__ import annotations

import json
from pathlib import PurePosixPath
from typing import Any

from monte.deployment.pool_keys import univ4_pool_id

RECORDED_INSTRUMENTS_ENV = "MARKET_DATA_RECORDED_INSTRUMENTS"
DEFAULT_RECORDED_INSTRUMENTS_DIR = "/etc/monte/recorded-instruments"
# Where generation writes the files, relative to the bundle.
BUNDLE_DIR = "etc/recorded-instruments"

# Every recorder: the keys each entry has, and the type of each key's value.
NATIVE_ID_RECORDERS: dict[str, dict[str, type]] = {
    "hyperliquid_recorder": {"coin": str},
    "binance_recorder": {"category": str, "symbol": str},
    "bitget_recorder": {"category": str, "symbol": str},
    "bybit_recorder": {"category": str, "symbol": str},
    "gate_recorder": {"category": str, "symbol": str},
    "kucoin_recorder": {"category": str, "symbol": str},
    "okx_recorder": {"inst_id": str},
    "cdc_recorder": {"instrument_name": str},
    "coinbase_recorder": {"product_id": str},
    "kraken_recorder": {"pair": str},
    "polymarket_recorder": {"token_id": str},
    "upbit_recorder": {"market": str},
    "extended_recorder": {"market": str},
    "lighter_recorder": {"market_index": int},
    "atlas_recorder": {"market_id": int},
    "travix_recorder": {"symbol": str},
    "databento_recorder": {"raw_symbol": str},
    "pyth_recorder": {"pyth_lazer_id": int},
    # A strategy's HelloTrade venue block names the same symbol `native_id`.
    "hellotrade_recorder": {"native_id": str},
    "kuru_recorder": {"market_address": str},
    "aftermath_perps_recorder": {"clearing_house_id": str},
    "kuru2_recorder": {"market_address": str},
    "crystal_recorder": {"market_address": str},
    "perpl_recorder": {"market_id": int},
    # A pool is named within its chain, so the chain is part of its native ID.
    "univ3_recorder": {"chain_id": int, "pool_address": str},
    # A v4 pool's ID is its key's hash, so the key is listed with it.
    "univ4_recorder": {
        "chain_id": int,
        "pool_id": str,
        "currency0": str,
        "currency1": str,
        "fee": int,
        "tick_spacing": int,
        "hooks": str,
    },
}

# The category each one-category unit (``spot`` or ``perp``) records, as a
# native-ID entry names it: Binance's own ``perp``, Bitget's, Gate's, and
# KuCoin's ``spot`` / ``perp``, Bybit's ``linear``, and an OKX instrument ID's
# ``-SWAP`` suffix.
_NATIVE_CATEGORY = {
    "binance_recorder": lambda entry: entry["category"],
    "bitget_recorder": lambda entry: entry["category"],
    "bybit_recorder": lambda entry: "perp" if entry["category"] == "linear" else entry["category"],
    "gate_recorder": lambda entry: entry["category"],
    "kucoin_recorder": lambda entry: entry["category"],
    "okx_recorder": lambda entry: "perp" if entry["inst_id"].endswith("-SWAP") else "spot",
}


def _entry_shape(keys: dict[str, type]) -> str:
    """How an entry looks, for error messages: ``{"market_index": 0}``."""
    placeholders = {int: "0", str: '"..."'}
    return "{" + ", ".join(f'"{key}": {placeholders[kind]}' for key, kind in keys.items()) + "}"


def _valid_native_id(value: Any, kind: type) -> bool:
    if kind is int:
        return isinstance(value, int) and not isinstance(value, bool) and value >= 0
    return isinstance(value, str) and bool(value) and value == value.strip()


# An entry may name its market for a reader, such as ``"KURU2.MONUSDC"`` beside
# an address. Recorders ignore it; it is never checked against the market.
COMMENT_KEY = "comment"
# Optional overrides per CLMM recorder binary.
EXPECTED_INSTRUMENT_KEY = "expected_instrument"
FACTORY_ADDRESS_KEY = "factory_address"
POOL_MANAGER_ADDRESS_KEY = "pool_manager_address"
_EXPECTED_INSTRUMENT_RECORDERS = {"univ3_recorder", "univ4_recorder"}
_FACTORY_ADDRESS_RECORDERS = {"univ3_recorder"}
_POOL_MANAGER_ADDRESS_RECORDERS = {"univ4_recorder"}


def parse_instruments(name: str, binary: str, value: Any) -> tuple[Any, ...]:
    """A recorder entry's ``instruments``: objects naming the venue's own
    IDs, in the shape ``NATIVE_ID_RECORDERS`` gives ``binary``."""
    native_keys = NATIVE_ID_RECORDERS.get(binary)
    if native_keys is None:
        raise ValueError(
            f"recorder {name}: {binary} has no recorded instruments entry shape; "
            "add it to NATIVE_ID_RECORDERS"
        )
    entry_shape = _entry_shape(native_keys)
    if not isinstance(value, list) or not value:
        raise ValueError(
            f"recorder {name}: instruments is required and must be a non-empty list, "
            f"such as [{entry_shape}]; there is no all"
        )
    optional_keys = {COMMENT_KEY}
    if binary in _EXPECTED_INSTRUMENT_RECORDERS:
        optional_keys.add(EXPECTED_INSTRUMENT_KEY)
    if binary in _FACTORY_ADDRESS_RECORDERS:
        optional_keys.add(FACTORY_ADDRESS_KEY)
    if binary in _POOL_MANAGER_ADDRESS_RECORDERS:
        optional_keys.add(POOL_MANAGER_ADDRESS_KEY)
    instruments: list[Any] = []
    seen: list[dict[str, Any]] = []
    for item in value:
        extra_keys = set(item) - set(native_keys) if isinstance(item, dict) else set()
        if (
            not isinstance(item, dict)
            or not set(native_keys).issubset(item)
            or not extra_keys.issubset(optional_keys)
            or not isinstance(item.get(COMMENT_KEY, ""), str)
            or (
                EXPECTED_INSTRUMENT_KEY in item
                and not _valid_native_id(item[EXPECTED_INSTRUMENT_KEY], str)
            )
            or (
                FACTORY_ADDRESS_KEY in item
                and not _valid_native_id(item[FACTORY_ADDRESS_KEY], str)
            )
            or (
                POOL_MANAGER_ADDRESS_KEY in item
                and not _valid_native_id(item[POOL_MANAGER_ADDRESS_KEY], str)
            )
            or not all(_valid_native_id(item[key], kind) for key, kind in native_keys.items())
        ):
            optional_names = ", ".join(f'"{key}"' for key in sorted(optional_keys))
            optional_desc = f"string field(s) {optional_names}"
            raise ValueError(
                f"recorder {name}: invalid instrument {item!r}; {binary} takes "
                f"{entry_shape} entries, each optionally with {optional_desc}"
            )
        if binary == "univ4_recorder":
            _check_univ4_pool_id(name, item)
        market = {key: item[key] for key in native_keys}
        if market in seen:
            raise ValueError(f"recorder {name}: instrument {market} is listed twice")
        seen.append(market)
        instruments.append(item)
    # A recorder reads one chain, through one RPC.
    chains = sorted({item["chain_id"] for item in instruments if "chain_id" in native_keys})
    if len(chains) > 1:
        raise ValueError(
            f"recorder {name}: instruments name chains {chains}; one recorder records one chain"
        )
    return tuple(instruments)


def _check_univ4_pool_id(name: str, item: dict[str, Any]) -> None:
    """Refuse a v4 entry whose key does not hash to its pool ID, as the
    recorder would at startup."""
    try:
        pool_id = univ4_pool_id(
            currency0=item["currency0"],
            currency1=item["currency1"],
            fee=item["fee"],
            tick_spacing=item["tick_spacing"],
            hooks=item["hooks"],
        )
    except ValueError as error:
        raise ValueError(f"recorder {name}: invalid pool key in {item!r}: {error}") from error
    if pool_id != item["pool_id"].lower():
        raise ValueError(
            f"recorder {name}: the pool key listed for {item['pool_id']} hashes to {pool_id}; "
            "a field of it is wrong"
        )


def file_name(service_name: str) -> str:
    return f"{service_name}.json"


def env_value(installed_dir: str, service_name: str) -> str:
    """Where the unit's recorded instruments file is installed."""
    return str(PurePosixPath(installed_dir) / file_name(service_name))


def file_contents(instruments: tuple[Any, ...]) -> str:
    return json.dumps({"instruments": list(instruments)}, indent=2) + "\n"


def native_category_errors(
    name: str,
    binary: str,
    instruments: tuple[Any, ...],
    category: str | None,
) -> list[str]:
    """Errors for native-ID entries a one-category unit would refuse at
    startup: an entry of the other category than the unit's ``spot`` or
    ``perp``."""
    entry_category = _NATIVE_CATEGORY.get(binary)
    if entry_category is None or category is None:
        return []
    return [
        f"{name}: a {category} unit cannot record {instrument!r}"
        for instrument in instruments
        if entry_category(instrument) != category
    ]
