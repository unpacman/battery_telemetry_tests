#!/usr/bin/env python3
"""
Tuya / Smart Life All-Device Historical Data Exporter (Auto-Oldest-Record Edition)
==================================================================================
A standalone, zero-dependency Python 3 tool for Windows 10 x64 (and macOS/Linux)
that automatically discovers ALL devices in your Smart Life / Tuya account,
accurately determines the OLDEST historical record available for each device
(scanning back to 2010 — over 16+ years ago — without making blind date assumptions
or stopping early on multi-year inactivity gaps), and exports every single data
point from that oldest record onwards into Excel-ready CSV files:

1. Zero-Assumption Oldest-Record Auto-Discovery Engine:
   - Scans every calendar year from 2010 to the present via /statistics/months
     without stopping early if a device was unplugged for several years in between.
   - Pinpoints the exact earliest day via pre-boundary daily probes (/statistics/days).
   - Cross-checks hardware lifecycle timestamps (create_time, active_time) without
     blindly trusting them if older cloud records exist (e.g. after re-pairing).
   - Cross-checks full-history event/status report logs (/report-logs, /logs).
   - Starts scraping from the earliest date found across all sources so not a single
     data point is ever missed.
2. Device Inventory & Live Status Snapshot (with automatic DP unit/scale conversion,
   e.g. raw 2305 -> 230.5 V, inspired by luizbizzio/tuya-smart-plug-exporter)
3. Lifetime Cumulative Totals (total kWh / sensor totals via /statistics/total)
4. Monthly Historical Statistics (auto-chunked by calendar year from oldest record)
5. Daily Historical Statistics (auto-chunked in 30-day windows from oldest record)
6. Hourly Historical Statistics (automatically fetched for every active day in history
   plus recent days so no hourly data point is missed)
7. Device Status Report & Event Logs (full pagination + 30-day window fallback)
8. Built-in Cleanup Utility (--cleanup / --clean-after-export) leaving ONLY your
   exported CSV/JSON files.

Inspired by:
- https://github.com/gnatali/tuya-conso (Tuya Cloud Statistics API extraction & CSV pivoting)
- https://github.com/jeremie-j/tuya-export-history (User UID device discovery & multi-granularity export)
- https://github.com/luizbizzio/tuya-smart-plug-exporter (DP scale/unit discovery for smart plugs)

BATTERY TELEMETRY INTEGRATION (v2.1)
- Besides the CSV/JSON files above, every run also writes two secret-free files for the local
  monitoring program (it never talks to the cloud itself):
    * bt_cloudstats.json   -> `battery_telemetry import-cloud`  (all devices: lifetime totals, monthly /
                              daily / hourly statistics, event logs -> shown in the dashboard "Devices" tab)
    * bt_history_plugN.json -> `battery_telemetry import`        (plug 1 / plug 2 event logs converted to
                              the same 30 s-style records the daemon records live)
  `BatteryTelemetry_Menu.bat` menu 9 > 2 (Cloud tools > Import) runs the exporter AND both imports for you.
- SECURITY CHANGES versus the stand-alone version: credentials are NOT written to disk unless you ask
  (--save-config / answer "y" in the wizard); the secret is typed hidden; the raw snapshot has every
  `local_key` removed; the cleanup utility refuses to run inside the program folder and never touches
  logs, archives or *.bak files outside the export folders.

Requirements:
- Standard Python 3.8+ (Uses ONLY built-in Python standard library modules — NO pip install required!)
"""

from __future__ import annotations

import sys

# Prevent Python from writing __pycache__ / .pyc bytecode files on the user's machine
sys.dont_write_bytecode = True

import argparse
import atexit
import calendar
import csv
import datetime as dt
import hashlib
import getpass
import hmac
import json
import os
import random
import re
import shutil
import tempfile
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path
from typing import Any, Dict, List, Optional, Set, Tuple

# ---------------------------------------------------------------------------
# Tuya Regional Data Center Endpoints
# Reference: https://apis.apievangelist.com/store/tuya-devices-api/
# ---------------------------------------------------------------------------
TUYA_REGIONS: Dict[str, Tuple[str, str]] = {
    "in": ("https://openapi.tuyain.com", "India Data Center"),
    "eu": ("https://openapi.tuyaeu.com", "Central Europe Data Center"),
    "us": ("https://openapi.tuyaus.com", "Western America Data Center"),
    "cn": ("https://openapi.tuyacn.com", "China Data Center"),
    "ue": ("https://openapi-ueaz.tuyaus.com", "Eastern America Data Center"),
    "we": ("https://openapi-weaz.tuyaeu.com", "Western Europe Data Center"),
    "sg": ("https://openapi-sg.iotbing.com", "Singapore Data Center"),
}

# Earliest scan year for automatic oldest-record discovery (2010 is 4 years before
# Tuya Inc. was founded in 2014, guaranteeing 16+ years of backward coverage).
EARLIEST_SCAN_YEAR = 2010

# Common energy/sensor statistic codes to probe if a smart plug does not list
# its statistic types via /all-statistic-type
FALLBACK_SMARTPLUG_STAT_CODES: List[Tuple[str, str]] = [
    ("add_ele", "sum"),
    ("ele", "sum"),
    ("forward_energy_total", "sum"),
    ("reverse_energy_total", "sum"),
]

# Common smart plug status codes to query in report-logs if a plug is offline
# and returns an empty live status array
FALLBACK_SMARTPLUG_LOG_CODES: List[str] = [
    "switch_1",
    "switch",
    "cur_power",
    "cur_voltage",
    "cur_current",
    "add_ele",
]

# Windows 10 reserved device filenames that cannot be used as file stems
WINDOWS_RESERVED_NAMES: Set[str] = {
    "CON", "PRN", "AUX", "NUL",
    "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9",
    "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
}

CONFIG_FILENAME = "tuya_config.json"
EMPTY_BODY_SHA256 = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"

# Track temporary files created during the current process so atexit/KeyboardInterrupt
# always cleans them up without leaving partial artifacts behind.
_ACTIVE_TEMP_FILES: Set[Path] = set()
_TEMP_LOCK = threading.Lock()


def _register_temp_file(path: Path) -> None:
    with _TEMP_LOCK:
        _ACTIVE_TEMP_FILES.add(path)


def _unregister_temp_file(path: Path) -> None:
    with _TEMP_LOCK:
        _ACTIVE_TEMP_FILES.discard(path)


def _emergency_temp_cleanup() -> None:
    """Automatically invoked at exit to delete any leftover .tmp files or __pycache__."""
    with _TEMP_LOCK:
        pending = list(_ACTIVE_TEMP_FILES)
        _ACTIVE_TEMP_FILES.clear()
    for tmp_path in pending:
        try:
            if tmp_path.exists():
                tmp_path.unlink()
        except Exception:
            pass
    try:
        script_dir = Path(__file__).resolve().parent
        pycache = script_dir / "__pycache__"
        if pycache.is_dir():
            shutil.rmtree(pycache, ignore_errors=True)
    except Exception:
        pass


atexit.register(_emergency_temp_cleanup)


# ---------------------------------------------------------------------------
# Tuya OpenAPI v2.0 HMAC-SHA256 Client (Hardened: Clock Sync, Retries, Backoff)
# ---------------------------------------------------------------------------
class TuyaCloudClient:
    """
    Lightweight, resilient Tuya OpenAPI client using Python's built-in urllib & hmac.
    Handles:
    - Tuya v2.0 HMAC-SHA256 signing with exact canonical query sorting
    - Automatic clock-skew detection & correction if Windows 10 clock is out of sync (Code 1013)
    - Automatic access_token refresh on expiration (Code 1010)
    - Exponential backoff with jitter on HTTP 429 / 5xx, rate limits (Code 1009), and transient drops
    - Request pacing to prevent triggering Tuya Cloud rate limiters
    """

    def __init__(
        self,
        access_id: str,
        access_secret: str,
        base_url: str,
        timeout: int = 25,
        max_retries: int = 4,
        rate_limit_ms: int = 50,
    ) -> None:
        self.access_id = access_id.strip()
        self.access_secret = access_secret.strip()
        self.base_url = base_url.rstrip("/")
        self.timeout = max(5, int(timeout))
        self.max_retries = max(1, int(max_retries))
        self.rate_limit_sec = max(0.0, float(rate_limit_ms) / 1000.0)

        self.access_token: Optional[str] = None
        self.token_expire_at: float = 0.0
        self.token_uid: Optional[str] = None
        self.time_offset_ms: int = 0
        self._last_request_ts: float = 0.0

    @staticmethod
    def _normalize_query_items(path: str, query_params: Optional[Dict[str, Any]] = None) -> Tuple[str, List[Tuple[str, str]]]:
        """
        Extracts the clean URL path and alphabetically sorted (key, value) pairs.
        Unquotes any pre-encoded query string from `path` so values are never double-encoded.
        """
        parsed = urllib.parse.urlsplit(path)
        clean_path = parsed.path or "/"
        merged_params: Dict[str, str] = {}

        if parsed.query:
            for k, v in urllib.parse.parse_qsl(parsed.query, keep_blank_values=True):
                merged_params[str(k)] = str(v)

        if query_params:
            for k, v in query_params.items():
                if v is not None and str(v) != "":
                    merged_params[str(k)] = str(v)

        sorted_items = sorted(merged_params.items(), key=lambda item: item[0])
        return clean_path, sorted_items

    @classmethod
    def canonical_path_and_query(cls, path: str, query_params: Optional[Dict[str, Any]] = None) -> str:
        """
        Builds the canonical URL path + alphabetically sorted query string required
        by Tuya's v2.0 HMAC-SHA256 signature specification.
        """
        clean_path, sorted_items = cls._normalize_query_items(path, query_params)
        if not sorted_items:
            return clean_path
        query_str = "&".join(f"{k}={v}" for k, v in sorted_items)
        return f"{clean_path}?{query_str}"

    @classmethod
    def build_actual_url(cls, base_url: str, path: str, query_params: Optional[Dict[str, Any]] = None) -> str:
        """Builds the properly URL-encoded HTTP request URL matching the signed parameters."""
        clean_path, sorted_items = cls._normalize_query_items(path, query_params)
        if not sorted_items:
            return f"{base_url}{clean_path}"
        encoded_query = urllib.parse.urlencode(sorted_items, safe=",:")
        return f"{base_url}{clean_path}?{encoded_query}"

    def compute_signature(
        self,
        method: str,
        canonical_url: str,
        timestamp_ms: str,
        access_token: Optional[str] = None,
        body: bytes = b"",
        nonce: str = "",
    ) -> str:
        """
        Computes Tuya's v2.0 HMAC-SHA256 signature:
        stringToSign = HTTPMethod + "\\n" + Content-SHA256 + "\\n" + Headers + "\\n" + Url
        signStr = client_id + (access_token if present) + t + nonce + stringToSign
        sign = HMAC-SHA256(signStr, secret).upper()
        """
        content_hash = hashlib.sha256(body).hexdigest() if body else EMPTY_BODY_SHA256
        string_to_sign = f"{method.upper()}\n{content_hash}\n\n{canonical_url}"
        token_part = access_token or ""
        payload = f"{self.access_id}{token_part}{timestamp_ms}{nonce}{string_to_sign}"
        digest = hmac.new(
            self.access_secret.encode("utf-8"),
            payload.encode("utf-8"),
            hashlib.sha256,
        ).hexdigest()
        return digest.upper()

    def _current_timestamp_ms(self) -> str:
        return str(int(time.time() * 1000) + self.time_offset_ms)

    def _update_clock_offset_if_needed(self, res: Dict[str, Any]) -> bool:
        """
        If Tuya returns a server timestamp `t` that differs significantly from local clock
        (or returns code 1013 'request time is invalid'), adjusts `self.time_offset_ms`.
        Returns True if an offset adjustment was made.
        """
        server_t = res.get("t")
        if server_t is not None:
            try:
                server_ms = int(server_t)
                local_ms = int(time.time() * 1000)
                new_offset = server_ms - local_ms
                if abs(new_offset - self.time_offset_ms) > 30_000:
                    self.time_offset_ms = new_offset
                    return True
            except Exception:
                pass
        return False

    def authenticate(self) -> Tuple[bool, str]:
        """Obtains a fresh access_token via GET /v1.0/token?grant_type=1."""
        path = "/v1.0/token"
        params = {"grant_type": "1"}
        res = self._raw_request("GET", path, params=params, use_token=False)
        if not res.get("success"):
            code = res.get("code", "unknown")
            msg = res.get("msg", "Authentication failed")
            return False, f"Tuya Error {code}: {msg}"

        result = res.get("result") or {}
        if not isinstance(result, dict) or not result.get("access_token"):
            return False, "Tuya Error: Missing access_token in authentication response"

        self.access_token = str(result["access_token"])
        try:
            expire_time = int(result.get("expire_time", 3600))
        except Exception:
            expire_time = 3600
        self.token_expire_at = time.time() + max(60, expire_time - 60)
        if result.get("uid"):
            self.token_uid = str(result.get("uid"))
        return True, "Authenticated"

    def _ensure_token(self) -> bool:
        if not self.access_token or time.time() >= self.token_expire_at:
            ok, _ = self.authenticate()
            return ok
        return True

    def _pace_request(self) -> None:
        if self.rate_limit_sec > 0:
            elapsed = time.time() - self._last_request_ts
            if elapsed < self.rate_limit_sec:
                time.sleep(self.rate_limit_sec - elapsed)
        self._last_request_ts = time.time()

    def _raw_request(
        self,
        method: str,
        path: str,
        params: Optional[Dict[str, Any]] = None,
        body_obj: Optional[Dict[str, Any]] = None,
        use_token: bool = True,
    ) -> Dict[str, Any]:
        body_bytes = json.dumps(body_obj).encode("utf-8") if body_obj is not None else b""
        url = self.build_actual_url(self.base_url, path, params)
        canonical_url = self.canonical_path_and_query(path, params)

        last_res: Dict[str, Any] = {"success": False, "code": "UNKNOWN", "msg": "No attempt made"}

        for attempt in range(1, self.max_retries + 1):
            if use_token:
                if not self._ensure_token():
                    return {"success": False, "code": "AUTH_FAILED", "msg": "Failed to obtain Tuya access token"}

            self._pace_request()

            timestamp_ms = self._current_timestamp_ms()
            token_for_sign = self.access_token if use_token else None
            signature = self.compute_signature(
                method=method,
                canonical_url=canonical_url,
                timestamp_ms=timestamp_ms,
                access_token=token_for_sign,
                body=body_bytes,
            )

            headers = {
                "client_id": self.access_id,
                "sign": signature,
                "t": timestamp_ms,
                "sign_method": "HMAC-SHA256",
                "Content-Type": "application/json",
                "User-Agent": "TuyaSmartLifeExporter/3.0 (Windows-10-x64; Python-Stdlib)",
            }
            if use_token and self.access_token:
                headers["access_token"] = self.access_token

            req = urllib.request.Request(
                url,
                data=body_bytes if body_bytes else None,
                headers=headers,
                method=method.upper(),
            )

            try:
                with urllib.request.urlopen(req, timeout=self.timeout) as resp:
                    raw_text = resp.read().decode("utf-8", errors="replace")
                    parsed_res = json.loads(raw_text)
                    if not isinstance(parsed_res, dict):
                        return {"success": False, "code": "INVALID_JSON_ROOT", "msg": str(parsed_res)}
                    last_res = parsed_res
            except urllib.error.HTTPError as e:
                err_text = e.read().decode("utf-8", errors="replace") if e.fp else str(e)
                try:
                    parsed_err = json.loads(err_text)
                    last_res = parsed_err if isinstance(parsed_err, dict) else {"success": False, "code": e.code, "msg": err_text}
                except Exception:
                    last_res = {"success": False, "code": e.code, "msg": err_text}

                if e.code in (429, 500, 502, 503, 504) and attempt < self.max_retries:
                    backoff = (0.4 * (2 ** (attempt - 1))) + random.uniform(0.05, 0.2)
                    time.sleep(backoff)
                    continue
            except Exception as e:
                last_res = {"success": False, "code": "NETWORK_ERROR", "msg": str(e)}
                if attempt < self.max_retries:
                    backoff = (0.4 * (2 ** (attempt - 1))) + random.uniform(0.05, 0.2)
                    time.sleep(backoff)
                    continue
                return last_res

            if last_res.get("success"):
                self._update_clock_offset_if_needed(last_res)
                return last_res

            err_code = str(last_res.get("code") or "")

            # Code 1013 = Request time is invalid (Windows 10 clock skew)
            if err_code == "1013" and attempt < self.max_retries:
                if self._update_clock_offset_if_needed(last_res):
                    continue

            # Code 1010 = Token expired -> invalidate token and retry immediately
            if use_token and err_code == "1010" and attempt < self.max_retries:
                self.access_token = None
                self.token_expire_at = 0.0
                continue

            # Code 1009 / 2006 / 429 = Frequency / rate limit exceeded -> backoff and retry
            if err_code in ("1009", "2006", "429", "500", "502", "503", "504") and attempt < self.max_retries:
                backoff = (0.5 * (2 ** (attempt - 1))) + random.uniform(0.05, 0.25)
                time.sleep(backoff)
                continue

            break

        return last_res

    def get(self, path: str, params: Optional[Dict[str, Any]] = None) -> Dict[str, Any]:
        """Performs a resilient authenticated GET request."""
        return self._raw_request("GET", path, params=params, use_token=True)


# ---------------------------------------------------------------------------
# Date, Numeric & Filename Helpers (Windows 10 Hardened)
# ---------------------------------------------------------------------------
def is_nonzero_stat_value(val: Any) -> bool:
    """
    Returns True if a Tuya statistical value represents an actual non-zero measurement.
    Handles string numbers like "0", "0.0", "0.00", "0.000", None, or empty strings.
    """
    if val is None:
        return False
    if isinstance(val, bool):
        return bool(val)
    s = str(val).strip()
    if not s:
        return False
    try:
        return abs(float(s)) > 1e-12
    except Exception:
        return True


def parse_ym_to_date(ym_str: str) -> Optional[dt.date]:
    """Parses 'YYYYMM' or 'YYYY-MM' into `dt.date(YYYY, MM, 1)`."""
    s = str(ym_str).strip().replace("-", "")
    if len(s) == 6 and s.isdigit():
        try:
            return dt.date(int(s[:4]), int(s[4:6]), 1)
        except Exception:
            return None
    return None


def parse_ymd_to_date(ymd_str: str) -> Optional[dt.date]:
    """Parses 'YYYYMMDD' or 'YYYY-MM-DD' into `dt.date(YYYY, MM, DD)`."""
    s = str(ymd_str).strip().replace("-", "")
    if len(s) == 8 and s.isdigit():
        try:
            return dt.date(int(s[:4]), int(s[4:6]), int(s[6:8]))
        except Exception:
            return None
    return None


def timestamp_to_date(ts_val: Any) -> Optional[dt.date]:
    """Converts a Tuya Unix timestamp (seconds or milliseconds) to a valid `dt.date`."""
    if ts_val is None or str(ts_val).strip() == "":
        return None
    try:
        val = float(ts_val)
        if val <= 0:
            return None
        if val > 1e11:
            val = val / 1000.0
        d = dt.datetime.fromtimestamp(val).date()
        # Filter out bogus 1970 epoch defaults
        if d.year < 2000:
            return None
        return d
    except Exception:
        return None


def prev_month_bounds(year: int, month: int) -> Tuple[dt.date, dt.date]:
    """Returns the (first_day, last_day) of the month immediately preceding (year, month)."""
    if month == 1:
        py, pm = year - 1, 12
    else:
        py, pm = year, month - 1
    last_day = calendar.monthrange(py, pm)[1]
    return dt.date(py, pm, 1), dt.date(py, pm, last_day)


def month_bounds(year: int, month: int) -> Tuple[dt.date, dt.date]:
    """Returns the (first_day, last_day) of (year, month)."""
    last_day = calendar.monthrange(year, month)[1]
    return dt.date(year, month, 1), dt.date(year, month, last_day)


def chunk_date_range(start_date: dt.date, end_date: dt.date, max_days: int = 30) -> List[Tuple[dt.date, dt.date]]:
    """Splits a [start_date, end_date] range into chunks of at most `max_days` days."""
    if start_date > end_date:
        start_date, end_date = end_date, start_date
    max_days = max(1, int(max_days))
    chunks: List[Tuple[dt.date, dt.date]] = []
    cur = start_date
    while cur <= end_date:
        chunk_end = min(end_date, cur + dt.timedelta(days=max_days - 1))
        chunks.append((cur, chunk_end))
        cur = chunk_end + dt.timedelta(days=1)
    return chunks


def chunk_month_range_by_year(start_date: dt.date, end_date: dt.date) -> List[Tuple[str, str]]:
    """
    Splits a [start_date, end_date] range into (YYYYMM, YYYYMM) pairs where
    start_month and end_month are ALWAYS in the same calendar year.
    Fixes the Tuya Cloud API bug documented in jeremie-j/tuya-export-history
    where monthly exports fail if start_month and end_month span different years.
    """
    if start_date > end_date:
        start_date, end_date = end_date, start_date
    chunks: List[Tuple[str, str]] = []
    for year in range(start_date.year, end_date.year + 1):
        m_start = start_date.month if year == start_date.year else 1
        m_end = end_date.month if year == end_date.year else 12
        chunks.append((f"{year:04d}{m_start:02d}", f"{year:04d}{m_end:02d}"))
    return chunks


def sanitize_filename(name: str) -> str:
    """
    Produces a clean, Windows 10-safe filename segment:
    - Strips forbidden characters (< > : " / \\ | ? * and ASCII control chars)
    - Collapses consecutive underscores and strips trailing periods/spaces
    - Guards against Windows reserved device names (CON, PRN, AUX, NUL, COM1-9, LPT1-9)
    - Caps length at 50 chars to respect Windows MAX_PATH (260 chars)
    """
    if not name:
        return "device"
    cleaned = re.sub(r'[<>:"/\\|?*\x00-\x1f]+', "_", str(name).strip())
    cleaned = re.sub(r"\s+", "_", cleaned)
    cleaned = re.sub(r"_+", "_", cleaned)
    cleaned = cleaned.strip("._ ")
    if not cleaned:
        return "device"
    if cleaned.upper() in WINDOWS_RESERVED_NAMES or cleaned.split(".")[0].upper() in WINDOWS_RESERVED_NAMES:
        cleaned = f"device_{cleaned}"
    return cleaned[:50]


def format_timestamp_ms(ts_val: Any) -> str:
    """Converts a Unix timestamp in milliseconds (or seconds) to local ISO string."""
    if ts_val is None or str(ts_val).strip() == "":
        return ""
    try:
        val = float(ts_val)
        if val <= 0:
            return ""
        if val > 1e11:
            val = val / 1000.0
        return dt.datetime.fromtimestamp(val).strftime("%Y-%m-%d %H:%M:%S")
    except Exception:
        return str(ts_val)


def apply_dp_scale(raw_value: Any, scale: Optional[int]) -> Any:
    """
    Applies Tuya Data Point (DP) power-of-10 scaling (e.g. raw 2305 with scale=1 -> 230.5).
    Inspired by luizbizzio/tuya-smart-plug-exporter.
    """
    if scale is None or scale <= 0:
        return raw_value
    try:
        if isinstance(raw_value, bool):
            return raw_value
        num = float(raw_value)
        scaled = round(num / (10 ** int(scale)), int(scale))
        return int(scaled) if scaled.is_integer() and int(scale) == 0 else scaled
    except Exception:
        return raw_value


# ---------------------------------------------------------------------------
# Device Discovery, Zero-Assumption Oldest-Date Finder & Historical Engine
# ---------------------------------------------------------------------------
class SmartLifeExporter:
    """Discovers all Smart Life devices, finds their oldest records, and exports all historical data."""

    def __init__(
        self,
        client: TuyaCloudClient,
        user_uid: str = "",
        sample_device_id: str = "",
        delimiter: str = ",",
        earliest_scan_year: int = EARLIEST_SCAN_YEAR,
    ) -> None:
        self.client = client
        self.user_uid = user_uid.strip()
        self.sample_device_id = sample_device_id.strip()
        self.delimiter = delimiter
        self.earliest_scan_year = min(EARLIEST_SCAN_YEAR, int(earliest_scan_year))

    @staticmethod
    def _extract_device_list_from_result(result: Any) -> Tuple[List[Dict[str, Any]], bool, str]:
        """Normalizes Tuya's varying device list payload shapes."""
        if isinstance(result, list):
            return [d for d in result if isinstance(d, dict)], False, ""
        if isinstance(result, dict):
            dev_list = (
                result.get("devices")
                if isinstance(result.get("devices"), list)
                else (result.get("list") if isinstance(result.get("list"), list) else [])
            )
            has_more = bool(result.get("has_more", False))
            next_key = str(result.get("last_row_key") or result.get("last_id") or "")
            return [d for d in dev_list if isinstance(d, dict)], has_more, next_key
        return [], False, ""

    def discover_all_devices(self, quiet: bool = False) -> List[Dict[str, Any]]:
        """
        Discovers all devices linked to the user's Smart Life account using multiple
        fallback strategies so the user gets their complete device list even if only
        some Tuya API permissions or IDs are provided.
        """
        devices_by_id: Dict[str, Dict[str, Any]] = {}

        # Step 1: If user_uid is missing but a sample_device_id was given, query that
        # device first to extract the owner `uid` automatically!
        if not self.user_uid and self.sample_device_id:
            if not quiet:
                print(f"[*] Inspecting sample Device ID ({self.sample_device_id}) to auto-detect your Smart Life User UID...")
            res = self.client.get(f"/v1.0/devices/{self.sample_device_id}")
            if res.get("success") and isinstance(res.get("result"), dict):
                dev = res["result"]
                dev_id = str(dev.get("id") or self.sample_device_id)
                devices_by_id[dev_id] = dev
                detected_uid = dev.get("uid")
                if detected_uid:
                    self.user_uid = str(detected_uid)
                    if not quiet:
                        print(f"    [+] Auto-detected Smart Life User UID: {self.user_uid}")

        # Step 2: Query /v1.0/users/{uid}/devices (used by jeremie-j/tuya-export-history)
        if self.user_uid:
            if not quiet:
                print(f"[*] Fetching all devices for Smart Life User UID ({self.user_uid})...")
            res = self.client.get(f"/v1.0/users/{self.user_uid}/devices")
            if res.get("success"):
                devs, _, _ = self._extract_device_list_from_result(res.get("result"))
                for d in devs:
                    if d.get("id"):
                        devices_by_id[str(d["id"])] = d
                if not quiet:
                    print(f"    [+] Found {len(devs)} device(s) via /v1.0/users/{{uid}}/devices")
            elif not quiet:
                msg = res.get("msg", "Unavailable")
                print(f"    [!] /v1.0/users/{{uid}}/devices returned: {res.get('code')} ({msg})")

        # Step 3: Also try /v1.0/iot-01/associated-users/devices (paginated cloud project endpoint)
        last_row_key = ""
        seen_cursors: Set[str] = set()
        for _ in range(20):
            params: Dict[str, Any] = {"size": 100}
            if last_row_key:
                params["last_row_key"] = last_row_key
            res = self.client.get("/v1.0/iot-01/associated-users/devices", params=params)
            if not res.get("success"):
                break
            devs, has_more, next_key = self._extract_device_list_from_result(res.get("result"))
            if not devs:
                break
            for d in devs:
                if d.get("id"):
                    dev_id = str(d["id"])
                    if dev_id not in devices_by_id:
                        devices_by_id[dev_id] = d
                    if not self.user_uid and d.get("uid"):
                        self.user_uid = str(d["uid"])
            if not has_more or not next_key or next_key in seen_cursors:
                break
            seen_cursors.add(next_key)
            last_row_key = next_key

        # Step 4: Also try /v2.0/cloud/thing/device (IoT Core v2.0 project device list, paginated)
        if not devices_by_id:
            for page_no in range(1, 11):
                res = self.client.get("/v2.0/cloud/thing/device", params={"page_size": 20, "page_no": page_no})
                if not res.get("success"):
                    break
                devs, _, _ = self._extract_device_list_from_result(res.get("result"))
                if not devs:
                    break
                for d in devs:
                    if d.get("id"):
                        dev_id = str(d["id"])
                        devices_by_id[dev_id] = d
                        if not self.user_uid and d.get("uid"):
                            self.user_uid = str(d["uid"])
                if len(devs) < 20:
                    break

        # Step 5: If we learned a UID during Step 3/4 and hadn't queried /v1.0/users/{uid}/devices yet
        if self.user_uid and len(devices_by_id) <= 1:
            res = self.client.get(f"/v1.0/users/{self.user_uid}/devices")
            if res.get("success"):
                devs, _, _ = self._extract_device_list_from_result(res.get("result"))
                for d in devs:
                    if d.get("id"):
                        devices_by_id[str(d["id"])] = d

        return list(devices_by_id.values())

    def fetch_device_specifications(self, device_id: str) -> Dict[str, Dict[str, Any]]:
        """
        Fetches DP scale, unit, and type metadata from GET /v1.0/devices/{device_id}/specifications.
        Returns { dp_code: { "unit": str, "scale": int, "type": str } }.
        """
        specs_by_code: Dict[str, Dict[str, Any]] = {}
        res = self.client.get(f"/v1.0/devices/{device_id}/specifications")
        if not res.get("success") or not isinstance(res.get("result"), dict):
            return specs_by_code

        result = res["result"]
        for section_key in ("status", "functions"):
            items = result.get(section_key)
            if not isinstance(items, list):
                continue
            for item in items:
                if not isinstance(item, dict) or not item.get("code"):
                    continue
                code = str(item["code"])
                dp_type = str(item.get("type") or "")
                raw_values = item.get("values")
                parsed_vals: Dict[str, Any] = {}
                if isinstance(raw_values, str) and raw_values.strip():
                    try:
                        parsed_vals = json.loads(raw_values)
                    except Exception:
                        parsed_vals = {}
                elif isinstance(raw_values, dict):
                    parsed_vals = raw_values

                unit = str(parsed_vals.get("unit") or "") if isinstance(parsed_vals, dict) else ""
                scale: Optional[int] = None
                if isinstance(parsed_vals, dict) and "scale" in parsed_vals:
                    try:
                        scale = int(parsed_vals["scale"])
                    except Exception:
                        scale = None

                specs_by_code[code] = {
                    "unit": unit,
                    "scale": scale,
                    "type": dp_type,
                }
        return specs_by_code

    def fetch_device_live_status(self, device_id: str, device_obj: Dict[str, Any]) -> List[Dict[str, Any]]:
        """Returns the current status data points (DPs) of a device."""
        if isinstance(device_obj.get("status"), list) and device_obj["status"]:
            return [s for s in device_obj["status"] if isinstance(s, dict)]
        res = self.client.get(f"/v1.0/devices/{device_id}/status")
        if res.get("success") and isinstance(res.get("result"), list):
            return [s for s in res["result"] if isinstance(s, dict)]
        return []

    def discover_statistic_types(self, device_id: str, category: str = "") -> List[Tuple[str, str]]:
        """
        Calls GET /v1.0/devices/{device_id}/all-statistic-type (like gnatali/tuya-conso)
        to discover all supported (code, stat_type) pairs for a device.
        """
        pairs: List[Tuple[str, str]] = []
        res = self.client.get(f"/v1.0/devices/{device_id}/all-statistic-type")
        # DIAGNOSTICS: say WHY nothing was found instead of silently skipping (permission, not
        # subscribed, wrong region, product without statistics ...).  Printed once per device.
        self._diag_report("all-statistic-type", res)
        if res.get("success") and isinstance(res.get("result"), list):
            for item in res["result"]:
                if isinstance(item, dict):
                    code = str(item.get("code") or "").strip()
                    stat_type = str(item.get("stat_type") or "sum").strip()
                    if code and (code, stat_type) not in pairs:
                        pairs.append((code, stat_type))

        # Fallback for smart plugs/sockets/switches/breakers if all-statistic-type returned empty
        if not pairs and category.lower() in ("cz", "pc", "kg", "dlq", "tdq", "znob", "dlj", ""):
            for code, stat_type in FALLBACK_SMARTPLUG_STAT_CODES:
                probe = self.client.get(
                    f"/v1.0/devices/{device_id}/statistics/total",
                    params={"code": code, "stat_type": stat_type},
                )
                if probe.get("success") and probe.get("result") is not None:
                    pairs.append((code, stat_type))
                elif not probe.get("success") and code == FALLBACK_SMARTPLUG_STAT_CODES[0][0]:
                    self._diag_report(f"statistics/total ({code})", probe)
        return pairs

    @staticmethod
    def _diag_hint(code: Any, msg: str) -> str:
        """Plain-language meaning of the Tuya errors we have seen for the statistics endpoints."""
        c, m = str(code), (msg or "").lower()
        if c in ("1106", "28841105", "28841107", "28841002") or "permission" in m or "not subscribed" in m or "no permissions" in m:
            return ("The project is NOT authorised for this API. iot.tuya.com -> Cloud -> Cloud Services: make sure "
                    "IoT Core is not expired, and that the Statistics / 'Beta APIs' service you ordered is AUTHORISED to "
                    "THIS project (open the service -> 'Authorize' / project list). Then wait ~10 minutes and retry.")
        if c in ("1004", "1005") or "sign" in m or "token" in m:
            return "Credentials problem (wrong Access ID/Secret, or wrong data centre)."
        if c in ("2001", "2009") or "device" in m and "not" in m:
            return "The device is not linked to this project: Devices -> Link App Account (use the same data centre)."
        if c == "1109" or "param" in m:
            return "The API accepted the call but rejected the parameters (the product may not expose statistics for this code)."
        return "See https://developer.tuya.com/en/docs/iot/error-code for this error number."

    def _diag_report(self, what: str, res: Dict[str, Any]) -> None:
        if res.get("success"):
            r = res.get("result")
            n = len(r) if isinstance(r, list) else (1 if r is not None else 0)
            print(f"    [diag] {what}: OK ({n} item(s))")
            return
        print(f"    [diag] {what}: FAILED - Tuya error {res.get('code')}: {res.get('msg')}")
        print(f"           -> {self._diag_hint(res.get('code'), str(res.get('msg') or ''))}")

    def fetch_cumulative_totals(
        self,
        device_id: str,
        stat_pairs: List[Tuple[str, str]],
    ) -> List[Dict[str, Any]]:
        """Fetches cumulative lifetime statistics via GET /v1.0/devices/{device_id}/statistics/total."""
        totals: List[Dict[str, Any]] = []
        for code, stat_type in stat_pairs:
            res = self.client.get(
                f"/v1.0/devices/{device_id}/statistics/total",
                params={"code": code, "stat_type": stat_type},
            )
            if not res.get("success"):
                continue
            result = res.get("result")
            total_val = result.get("total") if isinstance(result, dict) and "total" in result else result
            if total_val is not None:
                totals.append(
                    {
                        "code": code,
                        "stat_type": stat_type,
                        "metric": f"{code}_{stat_type}" if len(stat_pairs) > 1 else code,
                        "cumulative_total": total_val,
                    }
                )
        return totals

    def scan_all_years_monthly_and_find_oldest(
        self,
        device_id: str,
        dev_obj: Dict[str, Any],
        stat_pairs: List[Tuple[str, str]],
        end_date: dt.date,
        explicit_start_date: Optional[dt.date] = None,
    ) -> Tuple[dt.date, str, List[str], Dict[str, Dict[str, Any]]]:
        """
        ZERO-ASSUMPTION OLDEST-RECORD AUTO-DISCOVERY & FULL MONTHLY SCAN:
        1. Determines the scan start year: if `explicit_start_date` is provided, uses it;
           otherwise scans every single calendar year from `self.earliest_scan_year` (2010,
           4 years before Tuya Inc. was founded) through `end_date.year` WITHOUT stopping
           early on empty years (so multi-year inactivity gaps never hide older data!).
        2. Collects all monthly statistics across all years and identifies:
           - `earliest_nonzero_month_date`: the 1st of the earliest month with non-zero data
           - `earliest_daily_date_in_boundary`: probes `/statistics/days` in the earliest
             active month AND the month immediately preceding it (in case tiny readings
             at the end of the previous month rounded to 0.00 in monthly view)
           - `hardware_dates`: checks `create_time` and `active_time` on `dev_obj` (and via
             `GET /v1.0/devices/{device_id}` if missing)
        3. Computes the true oldest date across all statistical and hardware signals, trims
           synthetic pre-existence `"0.00"` monthly rows prior to the true oldest month,
           and preserves 100% of monthly rows from the oldest month through `end_date`.
        """
        # Check hardware timestamps
        hw_candidates: List[Tuple[dt.date, str]] = []
        for hw_field in ("create_time", "active_time"):
            d_hw = timestamp_to_date(dev_obj.get(hw_field))
            if d_hw:
                hw_candidates.append((d_hw, f"device.{hw_field} ({d_hw.isoformat()})"))

        if not hw_candidates:
            # Query single-device detail endpoint to check if create_time/active_time is there
            detail_res = self.client.get(f"/v1.0/devices/{device_id}")
            if detail_res.get("success") and isinstance(detail_res.get("result"), dict):
                detail_dev = detail_res["result"]
                for hw_field in ("create_time", "active_time"):
                    d_hw = timestamp_to_date(detail_dev.get(hw_field))
                    if d_hw:
                        hw_candidates.append((d_hw, f"device.{hw_field} ({d_hw.isoformat()})"))

        scan_start_year = explicit_start_date.year if explicit_start_date else self.earliest_scan_year
        if hw_candidates:
            earliest_hw_year = min(c[0].year for c in hw_candidates)
            scan_start_year = min(scan_start_year, earliest_hw_year)

        scan_start_date = explicit_start_date if explicit_start_date else dt.date(scan_start_year, 1, 1)
        year_chunks = chunk_month_range_by_year(scan_start_date, end_date)

        raw_rows_by_month: Dict[str, Dict[str, Any]] = {}
        columns: List[str] = []
        earliest_nonzero_ym: Optional[str] = None

        for code, stat_type in stat_pairs:
            col_name = f"{code}_{stat_type}" if len(stat_pairs) > 1 else code
            if col_name not in columns:
                columns.append(col_name)

            for start_ym, end_ym in year_chunks:
                res = self.client.get(
                    f"/v1.0/devices/{device_id}/statistics/months",
                    params={
                        "code": code,
                        "stat_type": stat_type,
                        "start_month": start_ym,
                        "end_month": end_ym,
                    },
                )
                if not res.get("success"):
                    continue
                result = res.get("result") or {}
                months_dict = result.get("months") if isinstance(result, dict) and "months" in result else result
                if isinstance(months_dict, dict):
                    for raw_ym, val in months_dict.items():
                        ym_str = str(raw_ym).strip()
                        if len(ym_str) == 6 and ym_str.isdigit():
                            ym_formatted = f"{ym_str[:4]}-{ym_str[4:6]}"
                        elif len(ym_str) == 7 and ym_str[4] == "-":
                            ym_formatted = ym_str
                        else:
                            continue
                        raw_rows_by_month.setdefault(ym_formatted, {})[col_name] = val
                        if is_nonzero_stat_value(val):
                            if earliest_nonzero_ym is None or ym_formatted < earliest_nonzero_ym:
                                earliest_nonzero_ym = ym_formatted

        # If the user forced an explicit --start-date, honor it directly
        if explicit_start_date is not None:
            filtered_months = {
                ym: vals
                for ym, vals in raw_rows_by_month.items()
                if ym >= explicit_start_date.strftime("%Y-%m")
            }
            return explicit_start_date, f"user_specified ({explicit_start_date.isoformat()})", columns, filtered_months

        candidate_dates: List[Tuple[dt.date, str]] = list(hw_candidates)

        # If we found an earliest non-zero month, probe daily statistics in the preceding month
        # and inside that earliest month to pinpoint the exact earliest daily record!
        if earliest_nonzero_ym is not None:
            ym_date = parse_ym_to_date(earliest_nonzero_ym)
            if ym_date is not None:
                candidate_dates.append((ym_date, f"monthly_statistics ({earliest_nonzero_ym})"))
                p_start, p_end = prev_month_bounds(ym_date.year, ym_date.month)
                m_start, m_end = month_bounds(ym_date.year, ym_date.month)

                earliest_day_found: Optional[dt.date] = None
                for probe_start, probe_end in ((p_start, p_end), (m_start, m_end)):
                    for code, stat_type in stat_pairs:
                        d_res = self.client.get(
                            f"/v1.0/devices/{device_id}/statistics/days",
                            params={
                                "code": code,
                                "stat_type": stat_type,
                                "start_day": probe_start.strftime("%Y%m%d"),
                                "end_day": probe_end.strftime("%Y%m%d"),
                            },
                        )
                        if not d_res.get("success"):
                            continue
                        d_result = d_res.get("result") or {}
                        days_dict = d_result.get("days") if isinstance(d_result, dict) and "days" in d_result else d_result
                        if isinstance(days_dict, dict):
                            for raw_d, d_val in days_dict.items():
                                if is_nonzero_stat_value(d_val):
                                    parsed_d = parse_ymd_to_date(str(raw_d))
                                    if parsed_d and (earliest_day_found is None or parsed_d < earliest_day_found):
                                        earliest_day_found = parsed_d
                if earliest_day_found is not None:
                    candidate_dates.append((earliest_day_found, f"daily_statistics_probe ({earliest_day_found.isoformat()})"))

        if candidate_dates:
            candidate_dates.sort(key=lambda item: item[0])
            oldest_date, oldest_reason = candidate_dates[0]
            all_sources_str = "; ".join(f"{src}" for _, src in candidate_dates)
            source_summary = f"Earliest={oldest_date.isoformat()} via {oldest_reason} [Checked: {all_sources_str}]"
        else:
            # If no statistics or hardware timestamps exist yet, default to 1 year ago (logs may still push it earlier)
            oldest_date = end_date - dt.timedelta(days=365)
            source_summary = f"fallback_1yr ({oldest_date.isoformat()})"

        oldest_ym = oldest_date.strftime("%Y-%m")
        filtered_months = {
            ym: vals
            for ym, vals in raw_rows_by_month.items()
            if ym >= oldest_ym and (any(is_nonzero_stat_value(v) for v in vals.values()) or (earliest_nonzero_ym is not None and ym >= earliest_nonzero_ym))
        }
        return oldest_date, source_summary, columns, filtered_months

    def fetch_daily_statistics(
        self,
        device_id: str,
        stat_pairs: List[Tuple[str, str]],
        start_date: dt.date,
        end_date: dt.date,
    ) -> Tuple[List[str], Dict[str, Dict[str, Any]], Optional[dt.date]]:
        """
        Fetches daily statistics across `start_date`..`end_date` in 30-day chunks.
        Returns (column_names, { "YYYY-MM-DD": { col: value, ... } }, earliest_nonzero_day).
        """
        day_chunks = chunk_date_range(start_date, end_date, max_days=30)
        rows_by_day: Dict[str, Dict[str, Any]] = {}
        columns: List[str] = []
        earliest_nonzero_day: Optional[dt.date] = None

        for code, stat_type in stat_pairs:
            col_name = f"{code}_{stat_type}" if len(stat_pairs) > 1 else code
            if col_name not in columns:
                columns.append(col_name)

            for chunk_start, chunk_end in day_chunks:
                res = self.client.get(
                    f"/v1.0/devices/{device_id}/statistics/days",
                    params={
                        "code": code,
                        "stat_type": stat_type,
                        "start_day": chunk_start.strftime("%Y%m%d"),
                        "end_day": chunk_end.strftime("%Y%m%d"),
                    },
                )
                if not res.get("success"):
                    continue
                result = res.get("result") or {}
                days_dict = result.get("days") if isinstance(result, dict) and "days" in result else result
                if isinstance(days_dict, dict):
                    for raw_day, val in days_dict.items():
                        d_str = str(raw_day).strip()
                        if len(d_str) == 8 and d_str.isdigit():
                            d_formatted = f"{d_str[:4]}-{d_str[4:6]}-{d_str[6:8]}"
                        else:
                            d_formatted = d_str
                        rows_by_day.setdefault(d_formatted, {})[col_name] = val
                        if is_nonzero_stat_value(val):
                            parsed_d = parse_ymd_to_date(d_formatted)
                            if parsed_d and (earliest_nonzero_day is None or parsed_d < earliest_nonzero_day):
                                earliest_nonzero_day = parsed_d

        return columns, rows_by_day, earliest_nonzero_day

    def fetch_hourly_statistics_complete(
        self,
        device_id: str,
        stat_pairs: List[Tuple[str, str]],
        daily_rows_by_day: Dict[str, Dict[str, Any]],
        start_date: dt.date,
        end_date: dt.date,
        hourly_days_mode: int = -1,
    ) -> Tuple[List[str], Dict[str, Dict[str, Any]]]:
        """
        Fetches hourly statistics without missing any active day:
        - If `hourly_days_mode == -1` (default "auto" complete mode):
          Queries `/statistics/hours` for EVERY historical date in `daily_rows_by_day`
          that had non-zero activity (even years ago!) PLUS the most recent 7 days.
        - If `hourly_days_mode == 0`: skips hourly statistics.
        - If `hourly_days_mode > 0`: queries the last `hourly_days_mode` days AND any
          historical active days if fewer than 365.
        """
        if hourly_days_mode == 0:
            return [], {}

        target_dates: Set[dt.date] = set()

        # Always include all dates that showed non-zero activity in daily_statistics
        for ymd_str, metric_map in daily_rows_by_day.items():
            if any(is_nonzero_stat_value(v) for v in metric_map.values()):
                parsed_d = parse_ymd_to_date(ymd_str)
                if parsed_d and start_date <= parsed_d <= end_date:
                    target_dates.add(parsed_d)

        # Also include the recent N days window (default 7 when auto/-1)
        recent_window = 7 if hourly_days_mode < 0 else hourly_days_mode
        recent_start = max(start_date, end_date - dt.timedelta(days=recent_window - 1))
        cur = recent_start
        while cur <= end_date:
            target_dates.add(cur)
            cur += dt.timedelta(days=1)

        sorted_dates = sorted(target_dates)
        rows_by_hour: Dict[str, Dict[str, Any]] = {}
        columns: List[str] = []

        for code, stat_type in stat_pairs:
            col_name = f"{code}_{stat_type}" if len(stat_pairs) > 1 else code
            if col_name not in columns:
                columns.append(col_name)

            for cur_date in sorted_dates:
                ymd = cur_date.strftime("%Y%m%d")
                res = self.client.get(
                    f"/v1.0/devices/{device_id}/statistics/hours",
                    params={
                        "code": code,
                        "stat_type": stat_type,
                        "date": ymd,
                    },
                )
                if res.get("success"):
                    result = res.get("result") or {}
                    hours_dict = result.get("hours") if isinstance(result, dict) and "hours" in result else result
                    if isinstance(hours_dict, dict):
                        for raw_hr, val in hours_dict.items():
                            hr_str = str(raw_hr).strip()
                            if len(hr_str) == 10 and hr_str.isdigit():
                                ts_label = f"{hr_str[:4]}-{hr_str[4:6]}-{hr_str[6:8]} {hr_str[8:10]}:00"
                            elif len(hr_str) == 2 and hr_str.isdigit():
                                ts_label = f"{cur_date.strftime('%Y-%m-%d')} {hr_str}:00"
                            else:
                                ts_label = f"{cur_date.strftime('%Y-%m-%d')} {hr_str}"
                            rows_by_hour.setdefault(ts_label, {})[col_name] = val

        return columns, rows_by_hour

    def fetch_device_logs(
        self,
        device_id: str,
        status_codes: List[str],
        specs_by_code: Dict[str, Dict[str, Any]],
        start_date: dt.date,
        end_date: dt.date,
        max_pages: int = 100,
    ) -> Tuple[List[Dict[str, Any]], Optional[dt.date]]:
        """
        Fetches historical status report logs & device event logs (ON/OFF events,
        voltage/power/current/sensor readings) across Tuya's v1.0 and v2.0 log endpoints:
        1. GET /v1.0/devices/{device_id}/report-logs
        2. GET /v2.0/cloud/thing/{device_id}/report-logs
        3. GET /v1.0/devices/{device_id}/logs
        4. GET /v2.0/cloud/thing/{device_id}/logs
        Queries from `min(start_date, 2010-01-01)` to `end_date` first so even logs older
        than statistics are discovered; if an endpoint rejects a wide time range,
        automatically falls back to `start_date..end_date`.
        Returns (collected_logs, earliest_log_date).
        """
        if start_date > end_date:
            start_date, end_date = end_date, start_date

        wide_start = min(start_date, dt.date(self.earliest_scan_year, 1, 1))
        wide_start_ms = int(dt.datetime.combine(wide_start, dt.time.min).timestamp() * 1000)
        bounded_start_ms = int(dt.datetime.combine(start_date, dt.time.min).timestamp() * 1000)
        end_ms = int(dt.datetime.combine(end_date, dt.time.max).timestamp() * 1000)
        # Tuya keeps device logs only for a limited time (commonly ~7 days) and often rejects wider ranges:
        # last-resort windows so something is returned instead of nothing.
        recent7_ms = int(dt.datetime.combine(max(start_date, end_date - dt.timedelta(days=6)), dt.time.min).timestamp() * 1000)
        start_candidates = list(dict.fromkeys([wide_start_ms, bounded_start_ms, recent7_ms]))

        effective_codes = list(dict.fromkeys(status_codes or list(specs_by_code.keys()) or FALLBACK_SMARTPLUG_LOG_CODES))
        codes_str = ",".join(effective_codes)

        collected_logs: List[Dict[str, Any]] = []
        seen_entries: Set[Tuple[str, str, str]] = set()
        earliest_log_date: Optional[dt.date] = None

        def _ingest_log_items(logs_list: Any, default_event_type: str) -> None:
            nonlocal earliest_log_date
            if not isinstance(logs_list, list):
                return
            for entry in logs_list:
                if not isinstance(entry, dict):
                    continue
                ts = entry.get("event_time") or entry.get("time") or ""
                code = str(entry.get("code") or entry.get("event_id") or "")
                raw_val = entry.get("value") if "value" in entry else entry.get("event_data", "")
                dedup = (str(ts), code, str(raw_val))
                if dedup in seen_entries:
                    continue
                seen_entries.add(dedup)

                d_log = timestamp_to_date(ts)
                if d_log and (earliest_log_date is None or d_log < earliest_log_date):
                    earliest_log_date = d_log

                spec = specs_by_code.get(code, {})
                scaled_val = apply_dp_scale(raw_val, spec.get("scale"))
                unit = spec.get("unit", "")

                collected_logs.append(
                    {
                        "datetime_local": format_timestamp_ms(ts),
                        "timestamp_ms": ts,
                        "code": code,
                        "raw_value": raw_val,
                        "scaled_value": scaled_val,
                        "unit": unit,
                        "event_type": str(entry.get("event_from") or default_event_type),
                        "spec_scale": spec.get("scale"),
                    }
                )

        # Endpoint 1 & 2: v1.0 and v2.0 status report-logs
        if codes_str:
            for report_path in (
                f"/v1.0/devices/{device_id}/report-logs",
                f"/v2.0/cloud/thing/{device_id}/report-logs",
            ):
                got_any_from_endpoint = False
                for candidate_start_ms in start_candidates:
                    last_row_key = ""
                    seen_cursors: Set[str] = set()
                    for _ in range(max_pages):
                        params: Dict[str, Any] = {
                            "codes": codes_str,
                            "start_time": candidate_start_ms,
                            "end_time": end_ms,
                            "size": 100,
                        }
                        if last_row_key:
                            params["last_row_key"] = last_row_key
                        res = self.client.get(report_path, params=params)
                        if not res.get("success"):
                            break
                        result = res.get("result") or {}
                        logs = result.get("logs") if isinstance(result, dict) else (result if isinstance(result, list) else [])
                        if not logs:
                            break
                        got_any_from_endpoint = True
                        _ingest_log_items(logs, "status_report")
                        has_more = bool(result.get("has_more", False)) if isinstance(result, dict) else False
                        next_key = str(result.get("last_row_key") or "") if isinstance(result, dict) else ""
                        if not has_more or not next_key or next_key in seen_cursors:
                            break
                        seen_cursors.add(next_key)
                        last_row_key = next_key
                    if got_any_from_endpoint or candidate_start_ms == start_candidates[-1]:
                        break
                if got_any_from_endpoint:
                    break

        # Endpoint 3 & 4: v1.0 and v2.0 general device event logs (types 1..10)
        for event_path in (
            f"/v1.0/devices/{device_id}/logs",
            f"/v2.0/cloud/thing/{device_id}/logs",
        ):
            got_any_from_endpoint = False
            for candidate_start_ms in start_candidates:
                last_row_key = ""
                seen_cursors = set()
                for _ in range(max_pages):
                    params = {
                        "type": "1,2,3,4,5,6,7,8,9,10",
                        "start_time": candidate_start_ms,
                        "end_time": end_ms,
                        "size": 100,
                    }
                    if last_row_key:
                        params["last_row_key"] = last_row_key
                    res = self.client.get(event_path, params=params)
                    if not res.get("success"):
                        break
                    result = res.get("result") or {}
                    logs = result.get("logs") if isinstance(result, dict) else (result if isinstance(result, list) else [])
                    if not logs:
                        break
                    got_any_from_endpoint = True
                    _ingest_log_items(logs, "device_log")
                    has_more = bool(result.get("has_more", False)) if isinstance(result, dict) else False
                    next_key = str(result.get("last_row_key") or "") if isinstance(result, dict) else ""
                    if not has_more or not next_key or next_key in seen_cursors:
                        break
                    seen_cursors.add(next_key)
                    last_row_key = next_key
                if got_any_from_endpoint or candidate_start_ms == start_candidates[-1]:
                    break
            if got_any_from_endpoint:
                break

        def _sort_key(row: Dict[str, Any]) -> Tuple[int, str]:
            try:
                return (0, f"{int(float(row.get('timestamp_ms') or 0)):020d}")
            except Exception:
                return (1, str(row.get("timestamp_ms") or ""))

        collected_logs.sort(key=_sort_key)
        return collected_logs, earliest_log_date


# ---------------------------------------------------------------------------
# Atomic File Writing Helpers (Prevents Corrupted Files & Handles Windows Excel Locks)
# ---------------------------------------------------------------------------
def _resolve_unlocked_path(filepath: Path) -> Path:
    """If `filepath` is locked by Excel on Windows, finds an available `name_1.csv` fallback."""
    if not filepath.exists():
        return filepath
    try:
        with filepath.open("a", encoding="utf-8"):
            return filepath
    except PermissionError:
        stem = filepath.stem
        suffix = filepath.suffix
        for counter in range(1, 100):
            candidate = filepath.with_name(f"{stem}_{counter}{suffix}")
            if not candidate.exists():
                return candidate
        return filepath


def write_csv_file(filepath: Path, headers: List[str], rows: List[Dict[str, Any]], delimiter: str = ",") -> Path:
    """
    Atomically writes a list of dicts to a UTF-8-BOM CSV file via a temporary file
    so interrupted runs never leave half-written CSVs, and Excel on Windows 10 opens
    every file cleanly on double-click.
    """
    filepath.parent.mkdir(parents=True, exist_ok=True)
    target_path = _resolve_unlocked_path(filepath)
    tmp_path = target_path.with_name(f".{target_path.name}.{os.getpid()}.tmp")
    _register_temp_file(tmp_path)
    try:
        with tmp_path.open("w", encoding="utf-8-sig", newline="") as f:
            writer = csv.DictWriter(f, fieldnames=headers, delimiter=delimiter, extrasaction="ignore")
            writer.writeheader()
            for row in rows:
                writer.writerow(row)
        os.replace(tmp_path, target_path)
    finally:
        _unregister_temp_file(tmp_path)
        if tmp_path.exists():
            try:
                tmp_path.unlink()
            except Exception:
                pass
    return target_path


def write_json_file(filepath: Path, data: Any) -> Path:
    """Atomically writes JSON data via a tracked temporary file."""
    filepath.parent.mkdir(parents=True, exist_ok=True)
    target_path = _resolve_unlocked_path(filepath)
    tmp_path = target_path.with_name(f".{target_path.name}.{os.getpid()}.tmp")
    _register_temp_file(tmp_path)
    try:
        with tmp_path.open("w", encoding="utf-8") as f:
            json.dump(data, f, indent=2, ensure_ascii=False)
        os.replace(tmp_path, target_path)
    finally:
        _unregister_temp_file(tmp_path)
        if tmp_path.exists():
            try:
                tmp_path.unlink()
            except Exception:
                pass
    return target_path


def create_unique_export_dir(base_output_dir: Path) -> Path:
    """Creates a guaranteed-unique timestamped export directory (safe against same-second race cases)."""
    base_output_dir.mkdir(parents=True, exist_ok=True)
    timestamp_tag = dt.datetime.now().strftime("%Y%m%d_%H%M%S")
    candidate = base_output_dir / f"export_{timestamp_tag}"
    counter = 2
    while candidate.exists():
        candidate = base_output_dir / f"export_{timestamp_tag}_{counter}"
        counter += 1
    candidate.mkdir(parents=True, exist_ok=False)
    return candidate


# ---------------------------------------------------------------------------
# Built-In Cleanup Utility (Leaves ONLY Exported Files, Removes Everything Else)
# ---------------------------------------------------------------------------
def run_cleanup_utility(
    work_dir: Path,
    config_path: Path,
    output_dir: Path,
    remove_credentials: bool = True,
    assume_yes: bool = False,
    quiet: bool = False,
) -> List[str]:
    """
    Scans `work_dir` and `output_dir` for any temporary files, Python caches, logs,
    and (when `remove_credentials=True`) saved credential/configuration files,
    deleting them while strictly preserving exported `.csv` and `.json` files inside `output_dir`.
    """
    candidates: List[Path] = []

    # SAFETY (Battery Telemetry): never sweep a program/data folder.  The sweep is meant for the throw-away
    # export folder only, so refuse when it looks like the monitoring program's own folder.
    for guard in (work_dir, output_dir, output_dir.parent):
        try:
            g = guard.resolve()
        except Exception:
            continue
        if any((g / marker).exists() for marker in ("battery_telemetry.exe", "config.ini", "status.json")) or g.name.lower() == "logs":
            if not quiet:
                print(f"[!] Cleanup refused: {g} looks like the Battery Telemetry program/data folder. "
                      "Run the exporter from its own folder (history_import) instead.")
            return []

    # 1. Temporary files (*.tmp, *.part, .*.tmp) in work_dir and inside output_dir
    for search_root in (work_dir, output_dir):
        if search_root.is_dir():
            for p in search_root.rglob("*"):
                if p.is_file() and (
                    p.suffix.lower() in (".tmp", ".part", ".pyc", ".pyo")
                    or (p.name.startswith(".") and p.name.endswith(".tmp"))
                ):
                    candidates.append(p)
                elif p.is_dir() and p.name in ("__pycache__", ".pytest_cache", ".mypy_cache", ".ruff_cache"):
                    candidates.append(p)

    # 2. Credential and local config artifacts in work_dir (never inside output_dir)
    if remove_credentials:
        for cfg_candidate in (
            config_path,
            work_dir / CONFIG_FILENAME,
            work_dir / "tinytuya.json",
            work_dir / "tuya-raw.json",
            work_dir / "devices.json",
            work_dir / ".env",
        ):
            resolved = cfg_candidate.resolve()
            if resolved.exists() and resolved not in [c.resolve() for c in candidates]:
                try:
                    resolved.relative_to(output_dir.resolve())
                except ValueError:
                    candidates.append(cfg_candidate)

    unique_candidates: List[Path] = []
    seen_paths: Set[Path] = set()
    for c in candidates:
        try:
            rp = c.resolve()
        except Exception:
            rp = c
        if rp not in seen_paths:
            seen_paths.add(rp)
            unique_candidates.append(c)

    if not unique_candidates:
        if not quiet:
            print("[+] Cleanup check complete: No temporary files, caches, or extra config files found.")
        return []

    if not quiet:
        print("\n" + "=" * 72)
        print("  CLEANUP UTILITY - FILES & CACHES TO REMOVE")
        print("=" * 72)
        print("The following non-export files/caches were found (your 'exports' folder is untouched):")
        for item in unique_candidates:
            kind = "Folder" if item.is_dir() else "File"
            print(f"  - [{kind}] {item.resolve()}")

    if not assume_yes and sys.stdin and sys.stdin.isatty():
        reply = input("\nProceed with removing these items? [y/N]: ").strip().lower()
        if reply not in ("y", "yes"):
            print("[*] Cleanup skipped — no files were removed.")
            return []

    removed_items: List[str] = []
    for item in unique_candidates:
        try:
            if item.is_dir():
                shutil.rmtree(item, ignore_errors=True)
                removed_items.append(str(item.resolve()))
            elif item.exists():
                item.unlink()
                removed_items.append(str(item.resolve()))
        except Exception as e:
            if not quiet:
                print(f"  [!] Could not remove {item}: {e}")

    if not quiet:
        print(f"[+] Cleanup complete! Removed {len(removed_items)} item(s). Only your exported files remain.\n")
    return removed_items


# ---------------------------------------------------------------------------
# Configuration Loader & Beginner-Friendly Interactive Setup Wizard
# ---------------------------------------------------------------------------
def load_existing_config(config_path: Path) -> Dict[str, Any]:
    """
    Loads credentials from `tuya_config.json`, or falls back to `.env` or `tinytuya.json`
    if present in the current directory (compatible with both reference projects).
    """
    config: Dict[str, Any] = {}

    if config_path.exists():
        try:
            loaded = json.loads(config_path.read_text(encoding="utf-8-sig"))
            if isinstance(loaded, dict):
                config.update(loaded)
        except Exception as e:
            print(f"[!] Could not parse {config_path}: {e}")

    tinytuya_path = Path("tinytuya.json")
    if tinytuya_path.exists():
        try:
            tt = json.loads(tinytuya_path.read_text(encoding="utf-8-sig"))
            if isinstance(tt, dict):
                if tt.get("apiKey"):
                    config.setdefault("access_id", tt.get("apiKey", ""))
                if tt.get("apiSecret"):
                    config.setdefault("access_secret", tt.get("apiSecret", ""))
                if tt.get("apiRegion"):
                    config.setdefault("region", tt.get("apiRegion", ""))
                if tt.get("apiDeviceID"):
                    config.setdefault("sample_device_id", tt.get("apiDeviceID", ""))
        except Exception:
            pass

    env_path = Path(".env")
    if env_path.exists():
        try:
            for line in env_path.read_text(encoding="utf-8-sig").splitlines():
                line = line.strip()
                if not line or line.startswith("#") or "=" not in line:
                    continue
                k, v = line.split("=", 1)
                k = k.strip()
                v = v.split("#", 1)[0].strip().strip('"').strip("'")
                if k in ("ACCESS_ID", "VITE_ACCESSKEY") and v:
                    config.setdefault("access_id", v)
                elif k in ("ACCESS_SECRET", "VITE_SECRETKEY") and v:
                    config.setdefault("access_secret", v)
                elif k in ("REGION",) and v:
                    config.setdefault("region", v.lower())
                elif k in ("VITE_TUYABASEURL",) and v:
                    config.setdefault("base_url", v)
                elif k in ("VITE_TUYAUSERID", "USER_UID") and v:
                    config.setdefault("user_uid", v)
                elif k in ("DEVICE_ID",) and v:
                    config.setdefault("sample_device_id", v)
                elif k in ("INSTALL_DATE", "START_DATE") and v:
                    config.setdefault("start_date", v)
        except Exception:
            pass

    return config


def auto_detect_region_and_auth(
    access_id: str,
    access_secret: str,
    preferred_region: str = "",
    user_uid: str = "",
    sample_device_id: str = "",
    rate_limit_ms: int = 50,
) -> Tuple[Optional[TuyaCloudClient], str, List[Dict[str, Any]]]:
    """
    Tests authentication and device visibility across Tuya regional endpoints
    so beginners never get stuck on region mismatch errors.
    """
    search_order = list(TUYA_REGIONS.keys())
    if preferred_region in TUYA_REGIONS:
        search_order.remove(preferred_region)
        search_order.insert(0, preferred_region)

    fallback_authenticated_client: Optional[TuyaCloudClient] = None
    fallback_region: str = ""
    last_error = "Unable to authenticate with any Tuya region."

    for reg_code in search_order:
        base_url, reg_label = TUYA_REGIONS[reg_code]
        client = TuyaCloudClient(
            access_id=access_id,
            access_secret=access_secret,
            base_url=base_url,
            rate_limit_ms=rate_limit_ms,
        )
        ok, msg = client.authenticate()
        if not ok:
            last_error = msg
            continue

        if fallback_authenticated_client is None:
            fallback_authenticated_client = client
            fallback_region = reg_code

        probe_exporter = SmartLifeExporter(client=client, user_uid=user_uid, sample_device_id=sample_device_id)
        devs = probe_exporter.discover_all_devices(quiet=True)
        if devs:
            print(f"[+] Connected to {reg_label} ({base_url}) with {len(devs)} device(s) found!")
            if probe_exporter.user_uid and not client.token_uid:
                client.token_uid = probe_exporter.user_uid
            return client, reg_code, devs

        if preferred_region in TUYA_REGIONS and preferred_region == reg_code:
            break

    if fallback_authenticated_client is not None:
        return fallback_authenticated_client, fallback_region, []

    print(f"[!] Authentication error: {last_error}")
    return None, "", []


def interactive_wizard(config_path: Path, existing: Dict[str, Any]) -> Dict[str, Any]:
    """Prompts the user in plain English on Windows 10 to configure credentials once."""
    if not sys.stdin or not sys.stdin.isatty():
        return existing

    print("\n" + "=" * 72)
    print("  TUYA / SMART LIFE ALL-DEVICE HISTORICAL EXPORTER - SETUP WIZARD")
    print("=" * 72)
    print("Let's connect to your Tuya Developer Cloud Project.")
    print("(Nothing is written to disk unless you agree at the end.)\n")

    default_id = str(existing.get("access_id") or "")
    prompt_id = f"1. Enter your Tuya Access ID / Client ID [{default_id}]: " if default_id else "1. Enter your Tuya Access ID / Client ID: "
    access_id = input(prompt_id).strip() or default_id

    default_secret = str(existing.get("access_secret") or "")
    masked_secret = (default_secret[:4] + "..." + default_secret[-4:]) if len(default_secret) > 8 else default_secret
    prompt_sec = (
        f"2. Enter your Tuya Access Secret / Client Secret [{masked_secret}]: "
        if default_secret
        else "2. Enter your Tuya Access Secret / Client Secret: "
    )
    access_secret = getpass.getpass(prompt_sec.replace(": ", " (hidden): ")).strip() or default_secret

    print("\n3. Choose your Tuya Cloud Data Center Region:")
    print("   [auto] Auto-Detect across all regions (Recommended!)")
    for code, (url, label) in TUYA_REGIONS.items():
        print(f"   [{code}]   {label} ({url})")
    default_reg = str(existing.get("region") or "auto")
    region = (input(f"   Select region [{default_reg}]: ").strip().lower() or default_reg)

    print("\n4. Smart Life App User UID (Recommended - found on Tuya IoT Platform under:")
    print("   Cloud -> Your Project -> Devices -> Link Tuya App Account -> UID column)")
    default_uid = str(existing.get("user_uid") or "")
    user_uid = input(f"   Enter your User UID (or press Enter if you only have a Device ID) [{default_uid}]: ").strip() or default_uid

    default_dev = str(existing.get("sample_device_id") or "")
    sample_device_id = default_dev
    if not user_uid:
        print("\n   [Optional] If you don't know your User UID, paste ANY single Device ID from")
        print("   your account and this tool will automatically look up your User UID and all other devices:")
        sample_device_id = input(f"   Sample Device ID (or press Enter to skip) [{default_dev}]: ").strip() or default_dev

    default_start = str(existing.get("start_date") or "auto")
    print("\n5. Historical export start date:")
    print("   Press Enter for 'auto' (Recommended! Automatically scans back to 2010 to find")
    print("   the exact oldest record for each device without missing a single data point)")
    start_date = (
        input(f"   Start date ('auto' or YYYY-MM-DD) [{default_start}]: ").strip()
        or default_start
    )

    cfg = {
        "access_id": access_id,
        "access_secret": access_secret,
        "region": region,
        "user_uid": user_uid,
        "sample_device_id": sample_device_id,
        "start_date": start_date,
    }
    # SECURITY: the secret is only written to disk if you explicitly agree (default: no).
    ans = input(f"\nSave these settings (INCLUDING the secret) to {config_path} for future runs? [y/N]: ").strip().lower()
    if ans in ("y", "yes"):
        write_json_file(config_path, cfg)
        print(f"[+] Saved configuration to {config_path.resolve()}  (remove it later with --cleanup)\n")
    else:
        print("[*] Nothing saved - you will be asked again next time.\n")
    return cfg



# ---------------------------------------------------------------------------
# Battery Telemetry integration: secret-free import files
# ---------------------------------------------------------------------------
BT_HISTORY_SCHEMA = "bt-history-v1"      # -> battery_telemetry import        (per plug, 30 s-style records)
BT_CLOUDSTATS_SCHEMA = "bt-cloudstats-v1"  # -> battery_telemetry import-cloud (all devices, statistics + events)
SECRET_KEYS = {"local_key", "localkey", "key", "secret", "token", "access_token", "sn", "uuid"}


def device_ref(device_id: str) -> str:
    """Stable, non-reversible 10-hex reference of a device id (the import files never contain real ids)."""
    return hashlib.sha256(str(device_id).encode("utf-8")).hexdigest()[:10]


def redact_secrets(obj: Any) -> Any:
    """Deep copy with every secret-looking field replaced by '<removed>' (raw device objects contain local_key!)."""
    if isinstance(obj, dict):
        return {k: ("<removed>" if str(k).lower() in SECRET_KEYS else redact_secrets(v)) for k, v in obj.items()}
    if isinstance(obj, list):
        return [redact_secrets(v) for v in obj]
    return obj


def _num(v: Any) -> Optional[float]:
    try:
        if isinstance(v, bool):
            return None
        f = float(v)
        return f if f == f and abs(f) < 1e15 else None
    except Exception:
        return None


def events_to_records(events: List[Dict[str, Any]], energy_scale: float = 1.0) -> List[Dict[str, Any]]:
    """Forward-fill plug log events into `bt-history-v1` records (one per event second).

    Accepts the rows produced by `fetch_device_logs` (timestamp_ms, code, raw_value, scaled_value, unit,
    spec_scale) AND raw Tuya log entries (event_time, code, value).  When the device specification gave a
    scale the physical value is used (V, W, A/mA, kWh/Wh); otherwise the classic defaults apply
    (voltage/power in 0.1 units, current in mA, energy in `energy_scale` Wh per unit)."""
    evs = []
    for e in events:
        try:
            raw_ts = e.get("timestamp_ms", e.get("event_time"))
            t = int(float(raw_ts))
            t = t // 1000 if t > 1e11 else t
            code = str(e["code"])
        except (KeyError, TypeError, ValueError, AttributeError):
            continue
        raw = e.get("raw_value", e.get("value"))
        evs.append((t, code, raw, e.get("scaled_value", raw), str(e.get("unit") or "").lower(), e.get("spec_scale")))
    evs.sort(key=lambda x: x[0])
    cur: Dict[str, Any] = {}
    energy_wh = 0.0
    out: List[Dict[str, Any]] = []
    for t, code, raw, scaled, unit, sc in evs:
        if t < 946684800:           # before year 2000: garbage timestamp
            continue
        try:
            if code in ("switch_1", "switch"):
                cur["relay"] = str(raw).strip().lower() in ("true", "1", "on")
            elif code == "cur_voltage":
                v = _num(scaled if sc is not None else raw)
                if v is None: continue
                cur["voltage_v"] = round(v if sc is not None else v * 0.1, 1)
            elif code == "cur_current":
                v = _num(scaled if sc is not None else raw)
                if v is None: continue
                cur["current_ma"] = round(v * 1000.0 if (sc is not None and unit == "a") else v)
            elif code == "cur_power":
                v = _num(scaled if sc is not None else raw)
                if v is None: continue
                cur["power_w"] = round(v * (1000.0 if unit == "kw" else 1.0) if sc is not None else v * 0.1, 1)
            elif code == "add_ele":
                v = _num(scaled if sc is not None else raw)
                if v is None or v < 0: continue
                energy_wh += (v * (1000.0 if unit == "kwh" else 1.0)) if sc is not None else v * energy_scale
                cur["energy_wh"] = round(energy_wh)
            else:
                continue
        except (TypeError, ValueError):
            continue
        rec = {"ts": t, **cur}
        if out and out[-1]["ts"] == t:
            out[-1] = rec            # several DPs in the same second -> one record
        else:
            out.append(rec)
    return out


def build_bt_device(dev: Dict[str, Any], category: str, product: str, oldest: dt.date, stat_pairs: List[Tuple[str, str]],
                    totals: List[Dict[str, Any]], monthly: Dict[str, Dict[str, Any]], daily: Dict[str, Dict[str, Any]],
                    hourly: Dict[str, Dict[str, Any]], logs: List[Dict[str, Any]], max_events: int) -> Dict[str, Any]:
    """One device entry of bt_cloudstats.json (no ids, keys, IPs or MACs)."""
    def series(rows: Dict[str, Dict[str, Any]]) -> Dict[str, Dict[str, float]]:
        out: Dict[str, Dict[str, float]] = {}
        for k, vals in rows.items():
            for metric, v in vals.items():
                n = _num(v)
                if n is not None:
                    out.setdefault(metric, {})[k] = n
        return out
    ev = []
    for row in logs[-max(0, max_events):]:
        try:
            t = int(float(row.get("timestamp_ms")))
            t = t // 1000 if t > 1e11 else t
        except (TypeError, ValueError):
            continue
        val = row.get("scaled_value")
        if not isinstance(val, (bool, int, float)):
            val = str(val)[:60]
        ev.append([t, str(row.get("code"))[:40], val, str(row.get("unit") or "")[:12]])
    return {
        "ref": device_ref(str(dev.get("id") or "")),
        "name": str(dev.get("name") or dev.get("custom_name") or "Device")[:60],
        "category": category[:20], "product": product[:60],
        "oldest": oldest.isoformat(),
        "totals": {str(t.get("metric") or t.get("code")): n for t in totals if (n := _num(t.get("cumulative_total"))) is not None},
        "monthly": series(monthly), "daily": series(daily), "hourly": series(hourly), "events": ev,
    }


def write_bt_files(out_dir: Path, bt_devices: List[Dict[str, Any]], plug_events: Dict[int, List[Dict[str, Any]]],
                   energy_scale: float) -> List[Path]:
    written: List[Path] = []
    now = int(time.time())
    if bt_devices:
        doc = {"schema": BT_CLOUDSTATS_SCHEMA, "exported_at": now, "devices": bt_devices}
        written.append(write_json_file(out_dir / "bt_cloudstats.json", doc))
    for n, evs in sorted(plug_events.items()):
        recs = events_to_records(evs, energy_scale=energy_scale)
        if recs:
            written.append(write_json_file(out_dir / f"bt_history_plug{n}.json", {"schema": BT_HISTORY_SCHEMA, "plug": n, "records": recs}))
    return written

# ---------------------------------------------------------------------------
# Comprehensive Self-Test Suite (Offline Unit + Edge Case Verification)
# ---------------------------------------------------------------------------
def run_self_test() -> int:
    """Runs offline verification of Tuya HMAC-SHA256 signing, date chunking, Windows sanitization, and cleanup."""
    print("[*] Running built-in self-test suite...")

    # 1. Verify Tuya HMAC-SHA256 signature calculation determinism & query canonicalization
    client = TuyaCloudClient("test_client_id", "test_secret_key", "https://openapi.tuyain.com")
    canon = client.canonical_path_and_query(
        "/v1.0/devices/dev123/statistics/days",
        {"end_day": "20260130", "start_day": "20260101", "code": "add_ele", "stat_type": "sum"},
    )
    assert canon == "/v1.0/devices/dev123/statistics/days?code=add_ele&end_day=20260130&start_day=20260101&stat_type=sum", f"Unexpected canonical URL: {canon}"
    sig = client.compute_signature("GET", canon, "1700000000000", access_token="tok_abc")
    assert len(sig) == 64 and sig.isupper(), "Signature must be 64-char uppercase hex SHA256"

    # 2. Verify cross-year month chunking & reversed date protection
    m_chunks = chunk_month_range_by_year(dt.date(2026, 11, 11), dt.date(2024, 5, 1))
    assert m_chunks == [
        ("202405", "202412"),
        ("202501", "202512"),
        ("202601", "202611"),
    ], f"Unexpected month chunks: {m_chunks}"

    # 3. Verify 30-day daily chunking
    d_chunks = chunk_date_range(dt.date(2026, 1, 1), dt.date(2026, 2, 15), max_days=30)
    assert len(d_chunks) == 2
    assert d_chunks[0] == (dt.date(2026, 1, 1), dt.date(2026, 1, 30))
    assert d_chunks[1] == (dt.date(2026, 1, 31), dt.date(2026, 2, 15))

    # 4. Verify Windows 10 reserved filename and special character sanitization
    assert sanitize_filename("CON") == "device_CON"
    assert sanitize_filename("AUX.txt") == "device_AUX.txt"
    assert sanitize_filename("Kitchen: Smart Plug <1> *Test*... ") == "Kitchen_Smart_Plug_1_Test"
    assert sanitize_filename("") == "device"

    # 5. Verify DP scaling and non-zero stat detection
    assert apply_dp_scale(2305, 1) == 230.5
    assert apply_dp_scale(1542, 2) == 15.42
    assert apply_dp_scale(True, 1) is True
    assert not is_nonzero_stat_value("0.00")
    assert not is_nonzero_stat_value(0)
    assert is_nonzero_stat_value("0.01")

    # 6. Verify atomic CSV writing and cleanup utility in an isolated temp folder
    with tempfile.TemporaryDirectory(prefix="tuya_selftest_") as tmpdir:
        tmp_root = Path(tmpdir)
        exp_dir = create_unique_export_dir(tmp_root / "exports")
        csv_path = write_csv_file(exp_dir / "test.csv", ["a", "b"], [{"a": 1, "b": "hello"}])
        assert csv_path.exists()
        dummy_cfg = tmp_root / CONFIG_FILENAME
        dummy_cfg.write_text("{}", encoding="utf-8")
        dummy_tmp = exp_dir / ".stale.tmp"
        dummy_tmp.write_text("stale", encoding="utf-8")
        dummy_pycache = tmp_root / "__pycache__"
        dummy_pycache.mkdir()
        (dummy_pycache / "mod.cpython-311.pyc").write_bytes(b"123")

        removed = run_cleanup_utility(
            work_dir=tmp_root,
            config_path=dummy_cfg,
            output_dir=tmp_root / "exports",
            remove_credentials=True,
            assume_yes=True,
            quiet=True,
        )
        assert not dummy_cfg.exists(), "Config file should be removed by cleanup"
        assert not dummy_tmp.exists(), "Temp file should be removed by cleanup"
        assert not dummy_pycache.exists(), "__pycache__ should be removed by cleanup"
        assert csv_path.exists(), "Exported CSV file MUST be preserved by cleanup!"
        assert len(removed) >= 3

    # 7. Battery Telemetry integration: secret redaction, device refs, event -> record conversion, cleanup guard
    snap = redact_secrets([{"id": "x1", "local_key": "SECRETKEY", "status": [{"code": "a", "value": 1}], "nested": {"key": "k2"}}])
    assert "SECRETKEY" not in json.dumps(snap) and "k2" not in json.dumps(snap) and snap[0]["id"] == "x1"
    assert device_ref("abc") == device_ref("abc") and len(device_ref("abc")) == 10 and device_ref("abc") != device_ref("abd")
    evs = [
        {"timestamp_ms": 1_790_000_000_000, "code": "switch_1", "raw_value": True, "scaled_value": True, "unit": "", "spec_scale": None},
        {"timestamp_ms": 1_790_000_000_000, "code": "cur_voltage", "raw_value": 2305, "scaled_value": 230.5, "unit": "V", "spec_scale": 1},
        {"timestamp_ms": 1_790_000_000_000, "code": "cur_power", "raw_value": 652, "scaled_value": 65.2, "unit": "W", "spec_scale": 1},
        {"timestamp_ms": 1_790_000_030_000, "code": "cur_current", "raw_value": 283, "scaled_value": 283, "unit": "mA", "spec_scale": 0},
        {"timestamp_ms": 1_790_000_060_000, "code": "add_ele", "raw_value": 2, "scaled_value": 0.002, "unit": "kWh", "spec_scale": 3},
        {"timestamp_ms": 1_790_000_090_000, "code": "add_ele", "raw_value": 3, "scaled_value": 3, "unit": "", "spec_scale": None},
        {"timestamp_ms": "garbage", "code": "switch_1", "raw_value": True},
        {"timestamp_ms": 5, "code": "switch_1", "raw_value": True},
    ]
    recs = events_to_records(evs, energy_scale=1.0)
    assert [r["ts"] for r in recs] == [1_790_000_000, 1_790_000_030, 1_790_000_060, 1_790_000_090], recs
    assert recs[0] == {"ts": 1_790_000_000, "relay": True, "voltage_v": 230.5, "power_w": 65.2}, recs[0]
    assert recs[1]["current_ma"] == 283 and recs[2]["energy_wh"] == 2 and recs[3]["energy_wh"] == 5, recs
    legacy = events_to_records([{"event_time": 1_790_000_000_000, "code": "cur_voltage", "value": 2305}, {"event_time": 1_790_000_000_000, "code": "cur_power", "value": 652}])
    assert legacy == [{"ts": 1_790_000_000, "voltage_v": 230.5, "power_w": 65.2}], legacy
    with tempfile.TemporaryDirectory(prefix="tuya_guard_") as tmpdir:
        prog = Path(tmpdir) / "BatteryTelemetry"
        (prog / "logs").mkdir(parents=True)
        (prog / "config.ini").write_text("[X]\n", encoding="utf-8")
        (prog / "logs" / "x.tmp").write_text("keep me", encoding="utf-8")
        assert run_cleanup_utility(prog, prog / CONFIG_FILENAME, prog / "exports", True, True, True) == []
        assert (prog / "logs" / "x.tmp").exists() and (prog / "config.ini").exists(), "cleanup must refuse inside the program folder"

    print("[+] All self-tests passed! Signature, URL canonicalization, Windows sanitization, DP scaling, Cleanup, secret redaction and BT conversion verified.")
    return 0


# ---------------------------------------------------------------------------
# Main CLI Entry Point
# ---------------------------------------------------------------------------
def main() -> int:
    parser = argparse.ArgumentParser(
        description="Export all historical statistics and logs from all devices in your Smart Life / Tuya account."
    )
    parser.add_argument("--config", default=CONFIG_FILENAME, help="Path to tuya_config.json (default: tuya_config.json)")
    parser.add_argument("--setup", action="store_true", help="Force re-running the interactive setup wizard")
    parser.add_argument("--access-id", help="Tuya Access ID / Client ID")
    parser.add_argument("--access-secret", help="Tuya Access Secret / Client Secret")
    parser.add_argument("--region", help="Tuya region code (in, eu, us, cn, ue, we, sg, or auto)")
    parser.add_argument("--base-url", help="Custom Tuya OpenAPI base URL (overrides --region)")
    parser.add_argument("--user-uid", help="Smart Life App User UID from Tuya Cloud project")
    parser.add_argument("--device-id", help="Optional single Device ID (used to auto-discover User UID or filter)")
    parser.add_argument(
        "--start-date",
        help="Start date: 'auto' (default - automatically discovers the oldest record back to 2010) or YYYY-MM-DD",
    )
    parser.add_argument("--end-date", help="Historical end date in YYYY-MM-DD format (default: today)")
    parser.add_argument(
        "--earliest-year",
        type=int,
        default=EARLIEST_SCAN_YEAR,
        help=f"Earliest calendar year to scan when auto-discovering oldest records (default: {EARLIEST_SCAN_YEAR})",
    )
    parser.add_argument(
        "--hourly-days",
        type=int,
        default=-1,
        help="Hourly export mode: -1 (default) exports hourly stats for ALL active days in history + last 7 days; N > 0 exports last N days; 0 skips",
    )
    parser.add_argument("--rate-limit-ms", type=int, default=50, help="Pacing delay in ms between API calls (default: 50)")
    parser.add_argument("--delimiter", default=",", help="CSV column delimiter: ',' (default) or ';' (European Excel)")
    parser.add_argument("--output-dir", default=os.environ.get("BT_EXPORT_DIR") or "exports",
                        help="Base folder for exported CSV/JSON files (default: environment BT_EXPORT_DIR, else ./exports)")
    parser.add_argument("--print-key", metavar="DEVICE_ID", default="",
                        help="Print ONLY the local key of that device on stdout (all messages go to stderr) and exit; "
                             "pipe it into `battery_telemetry plug-enable N` so the key is never displayed or stored")
    parser.add_argument(
        "--cleanup",
        action="store_true",
        help="Run the Cleanup Utility now (removes temporary files, caches, and saved credentials while keeping all exported CSV/JSON files) and exit",
    )
    parser.add_argument(
        "--clean-after-export",
        action="store_true",
        help="Automatically remove saved credentials and all temporary/cache files right after exporting, leaving ONLY the exported data folder",
    )
    parser.add_argument(
        "--yes",
        "-y",
        action="store_true",
        help="Skip confirmation prompts when running --cleanup",
    )
    parser.add_argument("--save-config", action="store_true", help="Allow writing credentials/user UID to tuya_config.json (off by default)")
    parser.add_argument("--plug1-id", default="", help="Device ID of Battery Telemetry plug 1 (to produce bt_history_plug1.json)")
    parser.add_argument("--plug2-id", default="", help="Device ID of Battery Telemetry plug 2 (to produce bt_history_plug2.json)")
    parser.add_argument("--energy-scale", type=float, default=1.0, help="Wh per add_ele log unit when the device spec has no scale (default 1.0)")
    parser.add_argument("--max-events", type=int, default=200000, help="Max event-log rows per device kept in bt_cloudstats.json (newest are kept)")
    parser.add_argument("--no-bt-json", action="store_true", help="Do not write the Battery Telemetry import files")
    parser.add_argument("--self-test", action="store_true", help="Run offline self-tests and exit")
    args = parser.parse_args()

    if args.self_test:
        return run_self_test()

    real_stdout = sys.stdout
    if args.print_key:
        sys.stdout = sys.stderr  # keep stdout clean: it carries only the key
    work_dir = Path.cwd()
    config_path = Path(args.config)
    output_base_dir = Path(args.output_dir)

    if args.cleanup:
        run_cleanup_utility(
            work_dir=work_dir,
            config_path=config_path,
            output_dir=output_base_dir,
            remove_credentials=True,
            assume_yes=args.yes,
            quiet=False,
        )
        return 0

    cfg = load_existing_config(config_path)

    # Environment (used by BatteryTelemetry_Menu.bat; never written to disk)
    for env_name, cfg_key in (("TUYA_ACCESS_ID", "access_id"), ("TUYA_ACCESS_SECRET", "access_secret"), ("TUYA_REGION", "region")):
        if os.environ.get(env_name) and not cfg.get(cfg_key):
            cfg[cfg_key] = os.environ[env_name].strip().lower() if cfg_key == "region" else os.environ[env_name].strip()
    if os.environ.get("TUYA_PLUG1_ID") and not args.plug1_id:
        args.plug1_id = os.environ["TUYA_PLUG1_ID"].strip()
    if os.environ.get("TUYA_PLUG2_ID") and not args.plug2_id:
        args.plug2_id = os.environ["TUYA_PLUG2_ID"].strip()

    # Apply CLI overrides
    if args.access_id:
        cfg["access_id"] = args.access_id
    if args.access_secret:
        cfg["access_secret"] = args.access_secret
    if args.region:
        cfg["region"] = args.region.lower()
    if args.base_url:
        cfg["base_url"] = args.base_url
    if args.user_uid:
        cfg["user_uid"] = args.user_uid
    if args.device_id:
        cfg["sample_device_id"] = args.device_id
    if args.start_date:
        cfg["start_date"] = args.start_date

    if args.setup or not cfg.get("access_id") or not cfg.get("access_secret"):
        cfg = interactive_wizard(config_path, cfg)

    access_id = str(cfg.get("access_id") or "").strip()
    access_secret = str(cfg.get("access_secret") or "").strip()
    region = str(cfg.get("region") or "auto").strip().lower()
    user_uid = str(cfg.get("user_uid") or "").strip()
    sample_device_id = str(cfg.get("sample_device_id") or "").strip()

    if not access_id or not access_secret:
        print("[!] Error: Access ID and Access Secret are required. Run with --setup to configure.")
        return 1

    today = dt.date.today()
    raw_start_cfg = str(cfg.get("start_date") or "auto").strip().lower()
    explicit_start_date: Optional[dt.date] = None
    if raw_start_cfg and raw_start_cfg != "auto":
        try:
            explicit_start_date = dt.date.fromisoformat(raw_start_cfg)
        except Exception:
            print(f"[!] Note: Unrecognized start date '{raw_start_cfg}'; switching to 'auto' oldest-record discovery.")
            explicit_start_date = None

    try:
        end_date = dt.date.fromisoformat(args.end_date.strip()) if args.end_date else today
    except Exception:
        print("[!] Invalid end date format; defaulting to today.")
        end_date = today

    if explicit_start_date and explicit_start_date > end_date:
        print(f"[*] Note: Start date ({explicit_start_date}) is after end date ({end_date}); swapping dates automatically.")
        explicit_start_date, end_date = end_date, explicit_start_date

    print("\n[*] Connecting to Tuya Cloud OpenAPI...")
    pre_discovered_devices: List[Dict[str, Any]] = []
    if cfg.get("base_url") and (args.base_url or (region not in TUYA_REGIONS and region != "auto")):
        client = TuyaCloudClient(
            access_id,
            access_secret,
            str(cfg["base_url"]),
            rate_limit_ms=args.rate_limit_ms,
        )
        ok, err = client.authenticate()
        if not ok:
            print(f"[!] Authentication failed against {cfg['base_url']}: {err}")
            return 1
        detected_region = "custom"
    else:
        preferred = region if region in TUYA_REGIONS else "in"
        client, detected_region, pre_discovered_devices = auto_detect_region_and_auth(
            access_id=access_id,
            access_secret=access_secret,
            preferred_region=preferred,
            user_uid=user_uid,
            sample_device_id=sample_device_id,
            rate_limit_ms=args.rate_limit_ms,
        )
        if not client:
            print("\n[!] Could not authenticate. Please verify:")
            print("    1. Your Access ID and Access Secret from https://developer.tuya.com -> Cloud -> Project Overview")
            print("    2. Your project has 'IoT Core', 'Smart Home Basic Service', and 'Statistics Service' enabled.")
            return 1

    exporter = SmartLifeExporter(
        client=client,
        user_uid=user_uid or (client.token_uid or ""),
        sample_device_id=sample_device_id,
        delimiter=args.delimiter,
        earliest_scan_year=args.earliest_year,
    )

    devices = pre_discovered_devices if pre_discovered_devices else exporter.discover_all_devices(quiet=False)

    if args.print_key:
        want = args.print_key.strip()
        for d in devices:
            if str(d.get("id") or "") == want and d.get("local_key"):
                real_stdout.write(str(d["local_key"]) + "\n")
                real_stdout.flush()
                return 0
        print(f"[!] No local key for device {want}: is the plug in the Smart Life account linked to this Tuya project?")
        return 1

    if (args.save_config or config_path.exists()) and not args.clean_after_export and exporter.user_uid and exporter.user_uid != cfg.get("user_uid"):
        cfg["user_uid"] = exporter.user_uid
        if detected_region in TUYA_REGIONS:
            cfg["region"] = detected_region
        try:
            write_json_file(config_path, cfg)
        except Exception:
            pass

    if not devices:
        print("\n" + "!" * 72)
        print("[!] Connected to Tuya Cloud, but 0 devices were returned.")
        print("    How to fix this in 60 seconds on https://developer.tuya.com:")
        print("    1. Open Cloud -> Development -> click your Project -> 'Devices' tab.")
        print("    2. Click 'Link Tuya App Account' -> confirm your Smart Life App appears there.")
        print("    3. Copy the 'UID' value from that table and run:")
        print("       python tuya_smartlife_exporter.py --setup")
        print("    4. Also check Cloud -> Cloud Services and ensure 'IoT Core' and")
        print("       'Smart Home Basic Service' subscriptions are active/extended.")
        print("!" * 72 + "\n")
        return 1

    out_dir = create_unique_export_dir(output_base_dir)

    mode_desc = (
        f"explicit start date {explicit_start_date} to {end_date}"
        if explicit_start_date
        else f"AUTO oldest-record discovery (scanning {exporter.earliest_scan_year}..{end_date.year} -> {end_date})"
    )
    print(f"\n[+] Discovered {len(devices)} device(s) in your Smart Life account!")
    print(f"[+] Export mode: {mode_desc}")
    print(f"[+] Saving exported files into:\n    {out_dir.resolve()}\n")

    inventory_rows: List[Dict[str, Any]] = []
    live_status_rows: List[Dict[str, Any]] = []
    all_totals_rows: List[Dict[str, Any]] = []
    all_monthly_rows: List[Dict[str, Any]] = []
    all_daily_rows: List[Dict[str, Any]] = []
    all_hourly_rows: List[Dict[str, Any]] = []
    all_log_rows: List[Dict[str, Any]] = []
    bt_devices: List[Dict[str, Any]] = []
    plug_events: Dict[int, List[Dict[str, Any]]] = {}
    plug_ids = {1: args.plug1_id.strip(), 2: args.plug2_id.strip()}

    for idx, dev in enumerate(devices, start=1):
        dev_id = str(dev.get("id") or f"unknown_{idx}")
        dev_name = str(dev.get("name") or dev.get("custom_name") or f"Device_{idx}")
        category = str(dev.get("category") or "")
        product_name = str(dev.get("product_name") or "")
        online = dev.get("online", "")
        safe_prefix = f"{sanitize_filename(dev_name)}_{sanitize_filename(dev_id[:10])}"

        print(f"[{idx}/{len(devices)}] Processing '{dev_name}' (ID: {dev_id}, Category: {category})...")

        # 1. Fetch DP Specifications (scale, unit) & Live Status
        specs_by_code = exporter.fetch_device_specifications(dev_id)
        status_list = exporter.fetch_device_live_status(dev_id, dev)
        status_codes: List[str] = []
        status_summary_parts: List[str] = []
        for st in status_list:
            if isinstance(st, dict) and st.get("code"):
                c_name = str(st["code"])
                raw_val = st.get("value")
                spec = specs_by_code.get(c_name, {})
                scaled_val = apply_dp_scale(raw_val, spec.get("scale"))
                unit = spec.get("unit", "")
                status_codes.append(c_name)
                unit_suffix = f" {unit}" if unit else ""
                status_summary_parts.append(f"{c_name}={scaled_val}{unit_suffix}")
                live_status_rows.append(
                    {
                        "device_id": dev_id,
                        "device_name": dev_name,
                        "category": category,
                        "dp_code": c_name,
                        "raw_value": raw_val,
                        "scaled_value": scaled_val,
                        "unit": unit,
                    }
                )

        # 2. Discover Statistical Data Types & Auto-Discover True Oldest Record Date
        stat_pairs = exporter.discover_statistic_types(dev_id, category=category)
        dev_totals: List[Dict[str, Any]] = []
        m_data: Dict[str, Dict[str, Any]] = {}
        d_data: Dict[str, Dict[str, Any]] = {}
        h_data: Dict[str, Dict[str, Any]] = {}
        device_oldest_date: dt.date = explicit_start_date if explicit_start_date else (end_date - dt.timedelta(days=365))
        oldest_source_detail: str = "no_statistics_or_logs"

        if stat_pairs:
            codes_label = ", ".join(f"{c} ({t})" for c, t in stat_pairs)
            print(f"    [+] Supported statistics metrics: {codes_label}")

            # 2a. Cumulative Totals
            dev_totals = exporter.fetch_cumulative_totals(dev_id, stat_pairs)
            for t_row in dev_totals:
                all_totals_rows.append(
                    {
                        "device_id": dev_id,
                        "device_name": dev_name,
                        **t_row,
                    }
                )

            # 2b. Full Multi-Year Monthly Scan & Oldest Record Detection
            device_oldest_date, oldest_source_detail, m_cols, m_data = (
                exporter.scan_all_years_monthly_and_find_oldest(
                    device_id=dev_id,
                    dev_obj=dev,
                    stat_pairs=stat_pairs,
                    end_date=end_date,
                    explicit_start_date=explicit_start_date,
                )
            )
            print(f"    [+] Oldest record boundary detected: {oldest_source_detail}")

            if m_data:
                dev_m_rows: List[Dict[str, Any]] = []
                for ym in sorted(m_data.keys()):
                    row = {"month": ym, **m_data[ym]}
                    dev_m_rows.append(row)
                    for metric_col, val in m_data[ym].items():
                        all_monthly_rows.append(
                            {
                                "device_id": dev_id,
                                "device_name": dev_name,
                                "month": ym,
                                "metric": metric_col,
                                "value": val,
                            }
                        )
                m_file = write_csv_file(
                    out_dir / f"{safe_prefix}_monthly_statistics.csv",
                    ["month"] + m_cols,
                    dev_m_rows,
                    delimiter=args.delimiter,
                )
                print(f"    [+] Saved {len(dev_m_rows)} monthly record(s) -> {m_file.name}")

            # 2c. Daily Statistics from `device_oldest_date` onwards (30-day chunks)
            d_cols, d_data, earliest_nonzero_day = exporter.fetch_daily_statistics(
                dev_id, stat_pairs, device_oldest_date, end_date
            )
            if earliest_nonzero_day and earliest_nonzero_day < device_oldest_date:
                device_oldest_date = earliest_nonzero_day

            if d_data:
                # Trim synthetic leading 0.00 days prior to the earliest actual record or hardware date,
                # while keeping 100% of days from the first active date through end_date
                effective_first_day = earliest_nonzero_day or device_oldest_date
                dev_d_rows: List[Dict[str, Any]] = []
                for ymd in sorted(d_data.keys()):
                    parsed_ymd = parse_ymd_to_date(ymd)
                    if parsed_ymd and parsed_ymd < effective_first_day and not any(is_nonzero_stat_value(v) for v in d_data[ymd].values()):
                        continue
                    row = {"date": ymd, **d_data[ymd]}
                    dev_d_rows.append(row)
                    for metric_col, val in d_data[ymd].items():
                        all_daily_rows.append(
                            {
                                "device_id": dev_id,
                                "device_name": dev_name,
                                "date": ymd,
                                "metric": metric_col,
                                "value": val,
                            }
                        )
                if dev_d_rows:
                    d_file = write_csv_file(
                        out_dir / f"{safe_prefix}_daily_statistics.csv",
                        ["date"] + d_cols,
                        dev_d_rows,
                        delimiter=args.delimiter,
                    )
                    print(f"    [+] Saved {len(dev_d_rows)} daily record(s) (from {dev_d_rows[0]['date']}) -> {d_file.name}")

            # 2d. Hourly Statistics across all active historical days + recent window
            if args.hourly_days != 0:
                h_cols, h_data = exporter.fetch_hourly_statistics_complete(
                    dev_id,
                    stat_pairs,
                    daily_rows_by_day=d_data,
                    start_date=device_oldest_date,
                    end_date=end_date,
                    hourly_days_mode=args.hourly_days,
                )
                if h_data:
                    dev_h_rows: List[Dict[str, Any]] = []
                    for hr_key in sorted(h_data.keys()):
                        row = {"hour": hr_key, **h_data[hr_key]}
                        dev_h_rows.append(row)
                        for metric_col, val in h_data[hr_key].items():
                            all_hourly_rows.append(
                                {
                                    "device_id": dev_id,
                                    "device_name": dev_name,
                                    "hour": hr_key,
                                    "metric": metric_col,
                                    "value": val,
                                }
                            )
                    h_file = write_csv_file(
                        out_dir / f"{safe_prefix}_hourly_statistics.csv",
                        ["hour"] + h_cols,
                        dev_h_rows,
                        delimiter=args.delimiter,
                    )
                    print(f"    [+] Saved {len(dev_h_rows)} hourly record(s) -> {h_file.name}")
        else:
            # Even if no statistics types exist, check hardware timestamps for oldest date
            hw_dates = [
                timestamp_to_date(dev.get("create_time")),
                timestamp_to_date(dev.get("active_time")),
            ]
            valid_hw = [d for d in hw_dates if d is not None]
            if valid_hw and explicit_start_date is None:
                device_oldest_date = min(valid_hw)
                oldest_source_detail = f"hardware_timestamp ({device_oldest_date.isoformat()})"
            print("    [-] No Cloud Statistics metrics reported for this device (checking full-history event/status logs next).")

        # 3. Device Event & Status Report Logs (queries back to 2010 to catch all stored logs!)
        logs, earliest_log_date = exporter.fetch_device_logs(
            dev_id,
            status_codes=status_codes,
            specs_by_code=specs_by_code,
            start_date=device_oldest_date,
            end_date=end_date,
        )
        if earliest_log_date and (explicit_start_date is None) and earliest_log_date < device_oldest_date:
            device_oldest_date = earliest_log_date
            oldest_source_detail = f"event_log ({earliest_log_date.isoformat()}) + {oldest_source_detail}"

        if logs:
            l_file = write_csv_file(
                out_dir / f"{safe_prefix}_event_logs.csv",
                ["datetime_local", "timestamp_ms", "code", "raw_value", "scaled_value", "unit", "event_type"],
                logs,
                delimiter=args.delimiter,
            )
            for entry in logs:
                all_log_rows.append(
                    {
                        "device_id": dev_id,
                        "device_name": dev_name,
                        **entry,
                    }
                )
            print(f"    [+] Saved {len(logs)} historical event/status log(s) -> {l_file.name}")
        else:
            print("    [-] No device event/report logs returned.")

        if not args.no_bt_json:
            bt_devices.append(build_bt_device(dev, category, product_name, device_oldest_date, stat_pairs, dev_totals,
                                              m_data, d_data, h_data, logs, args.max_events))
            for plug_n, pid in plug_ids.items():
                if pid and pid == dev_id and logs:
                    plug_events[plug_n] = logs

        inventory_rows.append(
            {
                "device_id": dev_id,
                "device_name": dev_name,
                "category": category,
                "product_name": product_name,
                "online": online,
                "ip": dev.get("ip", ""),
                "mac": dev.get("mac", ""),
                "time_zone": dev.get("time_zone", ""),
                "create_time": format_timestamp_ms(dev.get("create_time", "")) if dev.get("create_time") else "",
                "active_time": format_timestamp_ms(dev.get("active_time", "")) if dev.get("active_time") else "",
                "oldest_record_date": device_oldest_date.isoformat(),
                "oldest_record_source": oldest_source_detail,
                "live_status_summary": "; ".join(status_summary_parts),
            }
        )

    # Write combined master files across all devices
    write_csv_file(
        out_dir / "ALL_DEVICES_inventory.csv",
        [
            "device_id",
            "device_name",
            "category",
            "product_name",
            "online",
            "ip",
            "mac",
            "time_zone",
            "create_time",
            "active_time",
            "oldest_record_date",
            "oldest_record_source",
            "live_status_summary",
        ],
        inventory_rows,
        delimiter=args.delimiter,
    )
    if live_status_rows:
        write_csv_file(
            out_dir / "ALL_DEVICES_live_status.csv",
            ["device_id", "device_name", "category", "dp_code", "raw_value", "scaled_value", "unit"],
            live_status_rows,
            delimiter=args.delimiter,
        )
    if all_totals_rows:
        write_csv_file(
            out_dir / "ALL_DEVICES_cumulative_totals.csv",
            ["device_id", "device_name", "code", "stat_type", "metric", "cumulative_total"],
            all_totals_rows,
            delimiter=args.delimiter,
        )
    if all_monthly_rows:
        write_csv_file(
            out_dir / "ALL_DEVICES_monthly_statistics.csv",
            ["device_id", "device_name", "month", "metric", "value"],
            all_monthly_rows,
            delimiter=args.delimiter,
        )
    if all_daily_rows:
        write_csv_file(
            out_dir / "ALL_DEVICES_daily_statistics.csv",
            ["device_id", "device_name", "date", "metric", "value"],
            all_daily_rows,
            delimiter=args.delimiter,
        )
    if all_hourly_rows:
        write_csv_file(
            out_dir / "ALL_DEVICES_hourly_statistics.csv",
            ["device_id", "device_name", "hour", "metric", "value"],
            all_hourly_rows,
            delimiter=args.delimiter,
        )
    if all_log_rows:
        write_csv_file(
            out_dir / "ALL_DEVICES_event_logs.csv",
            [
                "device_id",
                "device_name",
                "datetime_local",
                "timestamp_ms",
                "code",
                "raw_value",
                "scaled_value",
                "unit",
                "event_type",
            ],
            all_log_rows,
            delimiter=args.delimiter,
        )

    write_json_file(out_dir / "ALL_DEVICES_raw_snapshot.json", redact_secrets(devices))
    bt_files = [] if args.no_bt_json else write_bt_files(out_dir, bt_devices, plug_events, args.energy_scale)

    print("\n" + "=" * 72)
    print("  EXPORT COMPLETE!")
    print("=" * 72)
    print(f"  Folder:             {out_dir.resolve()}")
    print(f"  Devices Exported:   {len(inventory_rows)}")
    print(f"  Lifetime Totals:    {len(all_totals_rows)}")
    print(f"  Monthly Stat Rows:  {len(all_monthly_rows)}")
    print(f"  Daily Stat Rows:    {len(all_daily_rows)}")
    print(f"  Hourly Stat Rows:   {len(all_hourly_rows)}")
    print(f"  Event/Status Logs:  {len(all_log_rows)}")
    for p in bt_files:
        print(f"  Import file:        {p.name}")
    print("  (raw snapshot: local keys removed)")
    print("=" * 72 + "\n")

    # Always sweep any temporary or cache artifacts automatically
    run_cleanup_utility(
        work_dir=work_dir,
        config_path=config_path,
        output_dir=output_base_dir,
        remove_credentials=False,
        assume_yes=True,
        quiet=True,
    )

    if args.clean_after_export:
        run_cleanup_utility(
            work_dir=work_dir,
            config_path=config_path,
            output_dir=output_base_dir,
            remove_credentials=True,
            assume_yes=True,
            quiet=False,
        )
    elif sys.stdin and sys.stdin.isatty() and config_path.exists():
        reply = input(
            "Would you like to run the Cleanup Utility now to remove saved credentials/config\n"
            "(leaving ONLY your exported CSV/JSON files)? [y/N]: "
        ).strip().lower()
        if reply in ("y", "yes"):
            run_cleanup_utility(
                work_dir=work_dir,
                config_path=config_path,
                output_dir=output_base_dir,
                remove_credentials=True,
                assume_yes=True,
                quiet=False,
            )

    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except KeyboardInterrupt:
        _emergency_temp_cleanup()
        print("\n[!] Export cancelled by user (all temporary files cleaned up).")
        sys.exit(130)