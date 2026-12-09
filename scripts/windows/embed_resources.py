#!/usr/bin/env python3
"""Embed AppIcon.ico (RT_GROUP_ICON #1) and VS_VERSION_INFO (RT_VERSION #1)
into a Windows PE executable without disturbing gpui-pre's RT_MANIFEST #1.
"""

import argparse
import ctypes
import re
import struct
import sys
from pathlib import Path

RT_ICON = 3
RT_GROUP_ICON = 14
RT_VERSION = 16
LANG_EN_US = 0x0409


def parse_version_quad(version: str) -> tuple[int, int, int, int]:
    """Extract a 4-part numeric Windows version tuple from a SemVer string."""
    core = re.split(r"[-+]", version.strip(), maxsplit=1)[0]
    parts = [int(p) for p in core.split(".") if p]
    if not parts or len(parts) > 4:
        raise ValueError(f"Invalid version string: {version!r}")
    while len(parts) < 4:
        parts.append(0)
    for part in parts:
        if not (0 <= part <= 65535):
            raise ValueError(f"Version component out of range (0..65535): {part}")
    return (parts[0], parts[1], parts[2], parts[3])


def build_icon_resources(ico_bytes: bytes) -> tuple[list[tuple[int, bytes]], bytes]:
    """Parse an .ico payload into (RT_ICON frames, RT_GROUP_ICON blob)."""
    reserved, ico_type, count = struct.unpack_from("<HHH", ico_bytes, 0)
    if reserved != 0 or ico_type != 1 or count == 0:
        raise ValueError("Invalid ICO header")
    frames: list[tuple[int, bytes]] = []
    grp_entries = bytearray()
    for idx in range(count):
        w, h, cc, res, planes, bpp, size, img_off = struct.unpack_from(
            "<BBBBHHII", ico_bytes, 6 + idx * 16
        )
        data = ico_bytes[img_off : img_off + size]
        if len(data) != size:
            raise ValueError(f"Truncated ICO frame {idx}")
        icon_id = idx + 1
        frames.append((icon_id, data))
        grp_entries += struct.pack(
            "<BBBBHHIH", w, h, cc, res, planes or 1, bpp or 32, size, icon_id
        )
    grp_blob = struct.pack("<HHH", 0, 1, count) + bytes(grp_entries)
    return frames, grp_blob


def _pad4(buf: bytearray) -> None:
    rem = len(buf) % 4
    if rem:
        buf.extend(b"\x00" * (4 - rem))


def _utf16z(text: str) -> bytes:
    return (text + "\x00").encode("utf-16le")


def _version_node(
    key: str,
    value_type: int,
    value_bytes: bytes = b"",
    value_len_override: int | None = None,
    children: list[bytes] | None = None,
) -> bytes:
    body = bytearray()
    body.extend(_utf16z(key))
    _pad4(body)
    if value_bytes:
        body.extend(value_bytes)
        _pad4(body)
    if children:
        for idx, child in enumerate(children):
            body.extend(child)
            if idx + 1 < len(children):
                _pad4(body)
    total_len = 6 + len(body)
    val_len = value_len_override if value_len_override is not None else len(value_bytes)
    return struct.pack("<HHH", total_len, val_len, value_type) + bytes(body)


def build_version_info(
    version: str,
    product_name: str,
    file_description: str,
    original_filename: str,
    internal_name: str,
    company_name: str = "Kindle Thing",
) -> bytes:
    """Build a standard Win32 VS_VERSION_INFO resource blob (en-US, UTF-16LE)."""
    v0, v1, v2, v3 = parse_version_quad(version)
    ver_ms = (v0 << 16) | v1
    ver_ls = (v2 << 16) | v3
    quad_str = f"{v0}.{v1}.{v2}.{v3}"

    fixed_info = struct.pack(
        "<13I",
        0xFEEF04BD,  # dwSignature
        0x00010000,  # dwStrucVersion
        ver_ms,  # dwFileVersionMS
        ver_ls,  # dwFileVersionLS
        ver_ms,  # dwProductVersionMS
        ver_ls,  # dwProductVersionLS
        0x0000003F,  # dwFileFlagsMask
        0x00000000,  # dwFileFlags
        0x00040004,  # dwFileOS = VOS_NT_WINDOWS32
        0x00000001,  # dwFileType = VFT_APP
        0x00000000,  # dwFileSubtype
        0x00000000,  # dwFileDateMS
        0x00000000,  # dwFileDateLS
    )

    entries = [
        ("CompanyName", company_name),
        ("FileDescription", file_description),
        ("FileVersion", quad_str),
        ("InternalName", internal_name),
        ("OriginalFilename", original_filename),
        ("ProductName", product_name),
        ("ProductVersion", version.strip()),
    ]
    string_nodes = []
    for k, v in entries:
        v_bytes = _utf16z(v)
        # String entries report wValueLength in UTF-16 code units (including NUL).
        string_nodes.append(
            _version_node(k, 1, v_bytes, value_len_override=len(v_bytes) // 2)
        )

    string_table = _version_node("040904B0", 1, children=string_nodes)
    string_file_info = _version_node("StringFileInfo", 1, children=[string_table])
    translation = struct.pack("<HH", LANG_EN_US, 0x04B0)
    var_node = _version_node("Translation", 0, translation)
    var_file_info = _version_node("VarFileInfo", 1, children=[var_node])

    return _version_node(
        "VS_VERSION_INFO",
        0,
        fixed_info,
        value_len_override=len(fixed_info),
        children=[string_file_info, var_file_info],
    )


def embed_windows_resources(
    exe_path: Path,
    ico_path: Path,
    version: str,
    product_name: str,
    file_description: str,
    original_filename: str,
    internal_name: str,
) -> None:
    frames, grp_blob = build_icon_resources(ico_path.read_bytes())
    ver_blob = build_version_info(
        version=version,
        product_name=product_name,
        file_description=file_description,
        original_filename=original_filename,
        internal_name=internal_name,
    )

    k32 = ctypes.WinDLL("kernel32", use_last_error=True)
    k32.BeginUpdateResourceW.argtypes = [ctypes.c_wchar_p, ctypes.c_int]
    k32.BeginUpdateResourceW.restype = ctypes.c_void_p
    k32.UpdateResourceW.argtypes = [
        ctypes.c_void_p,
        ctypes.c_void_p,
        ctypes.c_void_p,
        ctypes.c_uint16,
        ctypes.c_void_p,
        ctypes.c_uint32,
    ]
    k32.UpdateResourceW.restype = ctypes.c_int
    k32.EndUpdateResourceW.argtypes = [ctypes.c_void_p, ctypes.c_int]
    k32.EndUpdateResourceW.restype = ctypes.c_int

    handle = k32.BeginUpdateResourceW(str(exe_path), 0)
    if not handle:
        raise OSError(ctypes.get_last_error(), "BeginUpdateResourceW failed")
    ok = False
    try:
        for icon_id, data in frames:
            buf = ctypes.create_string_buffer(data, len(data))
            if not k32.UpdateResourceW(
                handle,
                ctypes.c_void_p(RT_ICON),
                ctypes.c_void_p(icon_id),
                LANG_EN_US,
                buf,
                len(data),
            ):
                raise OSError(
                    ctypes.get_last_error(), f"UpdateResourceW RT_ICON #{icon_id} failed"
                )
        grp_buf = ctypes.create_string_buffer(grp_blob, len(grp_blob))
        if not k32.UpdateResourceW(
            handle,
            ctypes.c_void_p(RT_GROUP_ICON),
            ctypes.c_void_p(1),
            LANG_EN_US,
            grp_buf,
            len(grp_blob),
        ):
            raise OSError(
                ctypes.get_last_error(), "UpdateResourceW RT_GROUP_ICON #1 failed"
            )
        ver_buf = ctypes.create_string_buffer(ver_blob, len(ver_blob))
        if not k32.UpdateResourceW(
            handle,
            ctypes.c_void_p(RT_VERSION),
            ctypes.c_void_p(1),
            LANG_EN_US,
            ver_buf,
            len(ver_blob),
        ):
            raise OSError(
                ctypes.get_last_error(), "UpdateResourceW RT_VERSION #1 failed"
            )
        ok = True
    finally:
        if not k32.EndUpdateResourceW(handle, 0 if ok else 1) and ok:
            raise OSError(ctypes.get_last_error(), "EndUpdateResourceW failed")


def run_self_test(ico_path: Path | None) -> None:
    assert parse_version_quad("0.4.0") == (0, 4, 0, 0)
    assert parse_version_quad("1.2.3-rc.1+build.42") == (1, 2, 3, 0)
    assert parse_version_quad("2.5.1.9") == (2, 5, 1, 9)
    blob = build_version_info(
        version="0.4.0",
        product_name="Kindle Thing",
        file_description="Kindle Thing",
        original_filename="kindle-thing.exe",
        internal_name="kindle-thing",
    )
    total_len, val_len, val_type = struct.unpack_from("<HHH", blob, 0)
    assert total_len == len(blob), f"{total_len} != {len(blob)}"
    assert val_len == 52, f"VS_FIXEDFILEINFO must be 52 bytes, got {val_len}"
    assert val_type == 0
    assert b"\xbd\x04\xef\xfe" in blob, "Missing VS_FIXEDFILEINFO magic"
    assert "Kindle Thing".encode("utf-16le") in blob
    assert "0.4.0.0".encode("utf-16le") in blob
    if ico_path is not None:
        frames, grp = build_icon_resources(ico_path.read_bytes())
        assert len(frames) > 0
        assert len(grp) == 6 + 14 * len(frames)
    print("embed_resources.py self-test OK")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--self-test", action="store_true")
    parser.add_argument("--exe", type=Path)
    parser.add_argument("--ico", type=Path)
    parser.add_argument("--version", default="0.0.0")
    parser.add_argument("--product-name", default="Kindle Thing")
    parser.add_argument("--description", default="Kindle Thing")
    parser.add_argument("--original-filename", default="kindle-thing.exe")
    parser.add_argument("--internal-name", default="kindle-thing")
    args = parser.parse_args()

    if args.self_test:
        run_self_test(args.ico)
        return 0

    if not args.exe or not args.ico:
        parser.error("--exe and --ico are required")
    embed_windows_resources(
        exe_path=args.exe,
        ico_path=args.ico,
        version=args.version,
        product_name=args.product_name,
        file_description=args.description,
        original_filename=args.original_filename,
        internal_name=args.internal_name,
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
