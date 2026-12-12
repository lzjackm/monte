from __future__ import annotations

import argparse
from collections import defaultdict
from dataclasses import dataclass
from datetime import datetime, timezone
import json
import logging
from pathlib import Path
import os
import tempfile
from typing import Any

from monte.market_data.avro_header import read_avro_metadata
from monte.market_data.legacy_market import (
    LEGACY_MARKET_FILE,
    InvalidSidecarError,
    segment_market_dir,
    sidecar_instrument,
)
from monte.market_data.segment_paths import (
    parse_avro_window as parse_avro_window,
    resolve_contained_path,
    validate_path_component,
)
from monte._hashing import file_sha256

JsonObject = dict[str, Any]
DEFAULT_CHANNEL = "default"
UTC = timezone.utc
CATALOG_SCHEMA_VERSION = 1
LOGGER = logging.getLogger(__name__)


@dataclass(frozen=True)
class PartitionKey:
    exchange: str
    instrument: str
    channel: str
    date: str

    @property
    def instrument_id(self) -> str:
        return f"{self.exchange}.{self.instrument}"

    def catalog_dir(self, root: Path) -> Path:
        parts = (
            validate_path_component(self.exchange, label="partition exchange"),
            validate_path_component(self.instrument, label="partition instrument"),
            validate_path_component(self.channel, label="partition channel"),
            validate_path_component(self.date, label="partition date"),
        )
        return resolve_contained_path(root, "/".join(parts))


@dataclass(frozen=True)
class Segment:
    partition: PartitionKey
    source_stream: str
    path: str
    start_ns: int
    end_ns: int | None
    closed: bool
    byte_size: int
    sha256: str

    def to_dict(self) -> JsonObject:
        return {
            "path": self.path,
            "source_stream": self.source_stream,
            "start_ns": self.start_ns,
            "end_ns": self.end_ns,
            "closed": self.closed,
            "byte_size": self.byte_size,
            "sha256": self.sha256,
        }


@dataclass(frozen=True)
class CatalogBuildSummary:
    scanned_files: int
    cataloged_segments: int
    skipped_files: int
    manifests_written: int
    catalog_root: Path

    def to_dict(self) -> JsonObject:
        return {
            "scanned_files": self.scanned_files,
            "cataloged_segments": self.cataloged_segments,
            "skipped_files": self.skipped_files,
            "manifests_written": self.manifests_written,
            "catalog_root": str(self.catalog_root),
        }


class UnresolvedMarketError(ValueError):
    """A market directory names its market neither in its segments' headers
    nor in a sidecar."""


def build_catalog(
    *,
    market_data_root: str | Path,
    catalog_root: str | Path,
    closed_only: bool = False,
) -> CatalogBuildSummary:
    """Write a manifest per partition for the segments under
    `market_data_root`. A segment whose market directory names no market is
    logged and skipped, so one unresolved market does not stop the build."""
    market_data_root = Path(market_data_root)
    catalog_root = Path(catalog_root)

    manifests: dict[PartitionKey, list[Segment]] = defaultdict(list)
    scanned_files = 0
    skipped_files = 0
    unresolved_dirs: set[Path] = set()
    for path in sorted(market_data_root.rglob("*.avro")):
        scanned_files += 1
        try:
            segment = segment_from_path(market_data_root, path, closed_only=closed_only)
        except UnresolvedMarketError as error:
            market_dir = segment_market_dir(path)
            if market_dir not in unresolved_dirs:
                unresolved_dirs.add(market_dir)
                LOGGER.error("Skipping segments of an unresolved market: %s", error)
            segment = None
        if segment is None:
            skipped_files += 1
            continue
        manifests[segment.partition].append(segment)

    for key, segments in manifests.items():
        write_manifest(
            catalog_root=catalog_root,
            market_data_root=market_data_root,
            key=key,
            segments=segments,
        )

    return CatalogBuildSummary(
        scanned_files=scanned_files,
        cataloged_segments=sum(len(segments) for segments in manifests.values()),
        skipped_files=skipped_files,
        manifests_written=len(manifests),
        catalog_root=catalog_root,
    )


def segment_from_path(
    market_data_root: Path,
    path: Path,
    *,
    closed_only: bool = False,
) -> Segment | None:
    try:
        relative = path.relative_to(market_data_root)
    except ValueError:
        return None
    parts = relative.parts
    if len(parts) < 6:
        return None
    year, month, day = parts[-4:-1]
    if not (_is_date_component(year, 4) and _is_date_component(month, 2) and _is_date_component(day, 2)):
        return None
    window = parse_avro_window(path)
    if window is None:
        return None
    start_ns, end_ns = window
    closed = end_ns is not None
    if closed_only and not closed:
        return None

    prefix = parts[:-4]
    classified = classify_partition(prefix, segment_path=path)
    if classified is None:
        return None
    key, source_stream = classified
    dated_key = PartitionKey(
        exchange=key.exchange,
        instrument=key.instrument,
        channel=key.channel,
        date=f"{year}-{month}-{day}",
    )
    return Segment(
        partition=dated_key,
        source_stream=source_stream,
        path=relative.as_posix(),
        start_ns=start_ns,
        end_ns=end_ns,
        closed=closed,
        byte_size=path.stat().st_size,
        sha256=file_sha256(path),
    )


# Each venue's market directories: its stream directories, the index of the
# stream in the path, and the path's depth. A market directory holds one
# market's segments for one stream.
MARKET_DIR_LAYOUTS: dict[str, tuple[frozenset[str], int, int]] = {
    "crystal": (frozenset({"incremental", "snapshot"}), 1, 3),
    "afperps": (frozenset({"order_events", "orderbook_snapshots", "funding"}), 1, 3),
    "kuru": (frozenset({"incremental", "snapshot"}), 1, 3),
    "kuru2": (frozenset({"incremental", "snapshot"}), 1, 3),
    "perpl": (frozenset({"order_events", "orderbook_snapshots"}), 1, 3),
    "univ3": (frozenset({"incremental", "snapshot"}), 2, 4),
    "univ4": (frozenset({"incremental", "snapshot"}), 2, 4),
    "coinbase": (frozenset({"events"}), 1, 3),
    "cdc": (frozenset({"events"}), 1, 3),
    "kraken": (frozenset({"events"}), 1, 3),
    "hellotrade": (frozenset({"events"}), 1, 3),
    "hyperliquid": (frozenset({"events"}), 1, 3),
    "polymarket": (frozenset({"events"}), 1, 3),
    "travix": (frozenset({"events"}), 1, 3),
    "upbit": (frozenset({"events"}), 1, 3),
    "pyth": (frozenset({"events"}), 1, 3),
    "arcx": (frozenset({"events", "snapshots"}), 2, 4),
    "bats": (frozenset({"events", "snapshots"}), 2, 4),
    "binance": (frozenset({"events"}), 2, 4),
    "bitget": (frozenset({"events"}), 2, 4),
    "db": (frozenset({"events", "snapshots"}), 2, 4),
    "edgx": (frozenset({"events", "snapshots"}), 2, 4),
    "iexg": (frozenset({"events", "snapshots"}), 2, 4),
    "xnas": (frozenset({"events", "snapshots"}), 2, 4),
    "xnys": (frozenset({"events", "snapshots"}), 2, 4),
    "bybit": (frozenset({"events"}), 2, 4),
    "gate": (frozenset({"events"}), 2, 4),
    "kucoin": (frozenset({"events"}), 2, 4),
    "okx": (frozenset({"events"}), 2, 4),
    "extended": (frozenset({"events"}), 2, 4),
    "lighter": (frozenset({"events"}), 2, 4),
    "atlas": (frozenset({"events"}), 2, 4),
}


def classify_partition(
    prefix: tuple[str, ...],
    *,
    segment_path: Path | None = None,
) -> tuple[PartitionKey, str] | None:
    """The partition a segment under the market directory `prefix` belongs
    to, and its stream, or None for a path that is no venue's market
    directory. The market comes from the segment's own header
    (`market_definition`), else the market directory's sidecar
    (`legacy-market.json`); never a checked-in config. With neither it is
    unresolved: `UnresolvedMarketError`. See
    docs/architecture/market-definitions.md."""
    if not prefix:
        return None
    exchange = prefix[0].lower()
    layout = MARKET_DIR_LAYOUTS.get(exchange)
    if layout is None:
        return None
    streams, stream_index, depth = layout
    if len(prefix) >= depth and prefix[stream_index] in streams:
        stream = prefix[stream_index]
        matched_depth = depth
    elif exchange in ("univ3", "univ4") and len(prefix) >= 3 and prefix[1] in streams:
        # Legacy Monad CLMM archives stored at `<venue>/<stream>/<pool>/...`.
        stream = prefix[1]
        matched_depth = 3
    else:
        return None
    venue = exchange.upper()
    instrument = header_instrument(segment_path) or _sidecar_instrument(segment_path)
    if instrument is None:
        market_dir = "/".join(prefix[:matched_depth])
        raise UnresolvedMarketError(
            f"unresolved {venue} market directory {market_dir}: no segment header "
            f"market_definition and no {LEGACY_MARKET_FILE}"
        )
    found_venue, _, symbol = instrument.partition(".")
    if found_venue != venue or not symbol:
        raise UnresolvedMarketError(
            f"{venue} market directory {'/'.join(prefix[:matched_depth])} names {instrument}, "
            f"not a {venue} instrument"
        )
    return _key(venue, symbol), stream


def _sidecar_instrument(segment_path: Path | None) -> str | None:
    if segment_path is None:
        return None
    try:
        return sidecar_instrument(segment_market_dir(segment_path))
    except InvalidSidecarError as error:
        raise UnresolvedMarketError(str(error)) from error


def write_manifest(
    *,
    catalog_root: Path,
    market_data_root: Path,
    key: PartitionKey,
    segments: list[Segment],
) -> Path:
    manifest_dir = key.catalog_dir(catalog_root)
    manifest_dir.mkdir(parents=True, exist_ok=True)
    manifest_path = manifest_dir / "manifest.json"
    payload = {
        "schema_version": CATALOG_SCHEMA_VERSION,
        "exchange": key.exchange,
        "instrument": key.instrument,
        "instrument_id": key.instrument_id,
        "channel": key.channel,
        "date": key.date,
        "market_data_root": str(market_data_root),
        "generated_at": datetime.now(UTC).isoformat().replace("+00:00", "Z"),
        "segment_count": len(segments),
        "closed_segment_count": sum(1 for segment in segments if segment.closed),
        "active_segment_count": sum(1 for segment in segments if not segment.closed),
        "segments": [
            segment.to_dict()
            for segment in sorted(
                segments,
                key=lambda segment: (
                    segment.start_ns,
                    segment.end_ns if segment.end_ns is not None else 2**63 - 1,
                    segment.source_stream,
                    segment.path,
                ),
            )
        ],
    }
    _atomic_write_json(manifest_path, payload)
    return manifest_path


def header_instrument(path: Path | None) -> str | None:
    """The instrument ID a recorder wrote into the segment's header as its
    `market_definition`, or None. See docs/architecture/market-definitions.md."""
    if path is None or not path.is_file():
        return None
    try:
        metadata = read_avro_metadata(path)
    except (OSError, ValueError):
        return None
    raw = metadata.get("market_definition")
    if not raw:
        return None
    try:
        instrument = json.loads(raw).get("instrument")
    except (ValueError, AttributeError):
        return None
    return instrument if isinstance(instrument, str) and "." in instrument else None


def header_symbol(path: Path | None) -> str | None:
    """The symbol (after the first dot) of the instrument the segment's
    header names, or None."""
    instrument = header_instrument(path)
    return None if instrument is None else instrument.split(".", 1)[1]



def normalize_symbol(value: str) -> str:
    return value.strip().upper().replace("/", "").replace("-", "").replace("_", "")


def main(argv: list[str] | None = None) -> int:
    parser = _arg_parser()
    args = parser.parse_args(argv)
    if args.command == "build":
        summary = build_catalog(
            market_data_root=args.market_data_root,
            catalog_root=args.catalog_root,
            closed_only=args.closed_only,
        )
        print(json.dumps(summary.to_dict(), indent=2))
        return 0
    parser.error("a command is required")
    return 2


def _arg_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="market-data-catalog",
        description="Build local market-data catalog manifests from Avro files.",
    )
    subparsers = parser.add_subparsers(dest="command")
    build = subparsers.add_parser("build", help="scan a market-data root and write manifests")
    build.add_argument("--market-data-root", required=True, help="market data root to scan")
    build.add_argument("--catalog-root", required=True, help="catalog root to write")
    build.add_argument(
        "--closed-only",
        action="store_true",
        help="skip active STARTNS.avro files that do not include an end timestamp",
    )
    return parser


def _key(exchange: str, instrument: str) -> PartitionKey:
    return PartitionKey(exchange=exchange, instrument=instrument, channel=DEFAULT_CHANNEL, date="")


def _is_date_component(value: str, width: int) -> bool:
    return len(value) == width and value.isdigit()


def _atomic_write_json(path: Path, payload: JsonObject) -> None:
    raw = f"{json.dumps(payload, indent=2, sort_keys=True)}\n"
    with tempfile.NamedTemporaryFile(
        "w",
        encoding="utf-8",
        dir=path.parent,
        prefix=f".{path.name}.",
        delete=False,
    ) as tmp:
        tmp.write(raw)
        tmp_path = Path(tmp.name)
    os.replace(tmp_path, path)


if __name__ == "__main__":
    raise SystemExit(main())
