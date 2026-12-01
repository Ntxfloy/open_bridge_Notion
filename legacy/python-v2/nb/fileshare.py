"""Capability-URL file sharing for MCP clients (images, PDFs, screenshots).

Each shared file or in-memory screenshot gets an unguessable 192-bit URL token
(`/files/<token>/<safe_name>`) so MCP clients like ClickUp Brain² can fetch
renders and screenshots over HTTPS without custom Authorization headers.
"""
import mimetypes
import re
import secrets
import threading
import time
from collections import OrderedDict
from pathlib import Path
from typing import Optional
from urllib.parse import quote

MAX_ITEMS = 500
TTL_SEC = 24 * 3600

_lock = threading.Lock()
_items: "OrderedDict[str, dict]" = OrderedDict()


def _safe_name(name: str) -> str:
    base = Path(name).name or "file"
    cleaned = re.sub(r"[^A-Za-z0-9._-]+", "_", base).strip("._")
    return cleaned[:120] or "file"


def _prune(now: float) -> None:
    expired = [k for k, v in _items.items() if now - v["ts"] > TTL_SEC]
    for k in expired:
        _items.pop(k, None)
    while len(_items) > MAX_ITEMS:
        _items.popitem(last=False)


def _guess_mime(filename: str, fallback: str = "application/octet-stream") -> str:
    mime, _ = mimetypes.guess_type(filename)
    return mime or fallback


def share_path(path: Path) -> tuple[str, str, str]:
    """Register an on-disk workspace file and return (token, url_filename, mime)."""
    now = time.time()
    name = _safe_name(path.name)
    mime = _guess_mime(path.name)
    tok = secrets.token_urlsafe(24)
    with _lock:
        _prune(now)
        _items[tok] = {"kind": "path", "path": path, "name": name, "mime": mime, "ts": now}
    return tok, quote(name), mime


def share_bytes(data: bytes, filename: str, mime: Optional[str] = None) -> tuple[str, str, str]:
    """Register in-memory bytes (e.g. a screenshot) and return (token, url_filename, mime)."""
    now = time.time()
    name = _safe_name(filename)
    mt = mime or _guess_mime(filename)
    tok = secrets.token_urlsafe(24)
    with _lock:
        _prune(now)
        _items[tok] = {"kind": "bytes", "data": data, "name": name, "mime": mt, "ts": now}
    return tok, quote(name), mt


def resolve(token: str) -> Optional[dict]:
    if not token or len(token) > 128:
        return None
    now = time.time()
    with _lock:
        item = _items.get(token)
        if not item:
            return None
        if now - item["ts"] > TTL_SEC:
            _items.pop(token, None)
            return None
        _items.move_to_end(token)
        return dict(item)
