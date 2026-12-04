#!/usr/bin/env python3
"""Embed an .ico file as RT_GROUP_ICON #1 into a Windows PE executable.

Uses Win32 BeginUpdateResourceW / UpdateResourceW / EndUpdateResourceW so
existing resources (such as gpui-pre's RT_MANIFEST #1) are preserved intact
without triggering MSVC LNK1241 duplicate-resource errors.
"""

import ctypes
import struct
import sys
from pathlib import Path

RT_ICON = 3
RT_GROUP_ICON = 14
LANG_EN_US = 0x0409


def parse_ico(ico_bytes: bytes):
    if len(ico_bytes) < 6:
        raise ValueError("ICO file too short")
    reserved, ico_type, count = struct.unpack_from("<HHH", ico_bytes, 0)
    if reserved != 0 or ico_type != 1 or count == 0:
        raise ValueError("Invalid ICO header")

    frames = []
    grp_entries = bytearray()
    for idx in range(count):
        off = 6 + idx * 16
        w, h, color_count, res, planes, bit_count, size, img_off = struct.unpack_from(
            "<BBBBHHII", ico_bytes, off
        )
        data = ico_bytes[img_off : img_off + size]
        if len(data) != size:
            raise ValueError(f"Truncated ICO frame {idx}")
        icon_id = idx + 1
        frames.append((icon_id, data))
        grp_entries += struct.pack(
            "<BBBBHHIH", w, h, color_count, res, planes or 1, bit_count or 32, size, icon_id
        )

    grp_blob = struct.pack("<HHH", 0, 1, count) + bytes(grp_entries)
    return frames, grp_blob


def embed_icon(exe_path: Path, ico_path: Path) -> None:
    frames, grp_blob = parse_ico(ico_path.read_bytes())

    kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel32.BeginUpdateResourceW.argtypes = [ctypes.c_wchar_p, ctypes.c_int]
    kernel32.BeginUpdateResourceW.restype = ctypes.c_void_p

    kernel32.UpdateResourceW.argtypes = [
        ctypes.c_void_p,
        ctypes.c_void_p,
        ctypes.c_void_p,
        ctypes.c_uint16,
        ctypes.c_void_p,
        ctypes.c_uint32,
    ]
    kernel32.UpdateResourceW.restype = ctypes.c_int

    kernel32.EndUpdateResourceW.argtypes = [ctypes.c_void_p, ctypes.c_int]
    kernel32.EndUpdateResourceW.restype = ctypes.c_int

    handle = kernel32.BeginUpdateResourceW(str(exe_path), 0)
    if not handle:
        raise OSError(ctypes.get_last_error(), f"BeginUpdateResourceW failed for {exe_path}")

    ok = False
    try:
        for icon_id, data in frames:
            buf = ctypes.create_string_buffer(data, len(data))
            if not kernel32.UpdateResourceW(
                handle,
                ctypes.c_void_p(RT_ICON),
                ctypes.c_void_p(icon_id),
                LANG_EN_US,
                buf,
                len(data),
            ):
                raise OSError(ctypes.get_last_error(), f"UpdateResourceW RT_ICON #{icon_id} failed")

        grp_buf = ctypes.create_string_buffer(grp_blob, len(grp_blob))
        if not kernel32.UpdateResourceW(
            handle,
            ctypes.c_void_p(RT_GROUP_ICON),
            ctypes.c_void_p(1),
            LANG_EN_US,
            grp_buf,
            len(grp_blob),
        ):
            raise OSError(ctypes.get_last_error(), "UpdateResourceW RT_GROUP_ICON #1 failed")
        ok = True
    finally:
        if not kernel32.EndUpdateResourceW(handle, 0 if ok else 1) and ok:
            raise OSError(ctypes.get_last_error(), "EndUpdateResourceW failed")


def main() -> None:
    if len(sys.argv) != 3:
        raise SystemExit("Usage: embed-win-icon.py <exe-path> <ico-path>")
    exe_path = Path(sys.argv[1])
    ico_path = Path(sys.argv[2])
    embed_icon(exe_path, ico_path)
    print(f"Embedded {ico_path.name} into {exe_path}")


if __name__ == "__main__":
    main()
