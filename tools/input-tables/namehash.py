"""The title's hash of a name, shared by the scripts of this folder.

The same hash as ``crates/larp-hle/src/namehash.rs``: ``joaat`` folds the name to lower case
first (``namehash::joaat``), ``ignore_case=False`` hashes it as written
(``namehash::joaat_as_written``). Like the Rust side, the name is encoded to UTF-8 first and
only its ASCII bytes are folded (``bytes.lower``, as ``to_ascii_lowercase``), so a name with
non-ASCII letters hashes the same in both.
"""

from __future__ import annotations


def joaat(name: str, ignore_case: bool = True) -> int:
    """The title's hash of a name (``namehash::joaat`` / ``joaat_as_written``)."""
    h = 0
    data = name.encode("utf-8")
    for b in (data.lower() if ignore_case else data):
        h = (h + b) & 0xFFFFFFFF
        h = (h + (h << 10)) & 0xFFFFFFFF
        h ^= h >> 6
    h = (h + (h << 3)) & 0xFFFFFFFF
    h ^= h >> 11
    return (h + (h << 15)) & 0xFFFFFFFF
