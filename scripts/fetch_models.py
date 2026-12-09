#!/usr/bin/env python3
"""Fetch and SHA-256-verify bundled ONNX models from assets/models/manifest.json,
and optionally emit an ICE38/ICE64-compliant WiX v5 ComponentGroup fragment.
"""

import argparse
import hashlib
import json
import sys
import urllib.request
import uuid
import xml.sax.saxutils as saxutils
from pathlib import Path

MODEL_GUID_NAMESPACE = uuid.UUID("c4b9e6d0-3a28-4f19-8b75-1e4d0a6f92c3")


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        while True:
            chunk = f.read(65536)
            if not chunk:
                break
            h.update(chunk)
    return h.hexdigest()


def ensure_model(entry: dict, out_dir: Path) -> Path:
    filename = entry["filename"]
    expected = entry["sha256"].strip().lower()
    url = entry["url"]
    dest = out_dir / filename

    if dest.is_file() and sha256_file(dest) == expected:
        print(f"Cached model verified: {filename} ({dest.stat().st_size:,} bytes)")
        return dest

    out_dir.mkdir(parents=True, exist_ok=True)
    tmp = dest.with_suffix(dest.suffix + ".download")
    print(f"Downloading {filename} from {url} ...")
    req = urllib.request.Request(url, headers={"User-Agent": "kindle-thing-ci/1.0"})
    h = hashlib.sha256()
    with urllib.request.urlopen(req, timeout=120) as resp, tmp.open("wb") as out:
        while True:
            chunk = resp.read(65536)
            if not chunk:
                break
            h.update(chunk)
            out.write(chunk)
    actual = h.hexdigest()
    if actual != expected:
        tmp.unlink(missing_ok=True)
        raise RuntimeError(
            f"SHA-256 mismatch for {filename}: got {actual}, expected {expected}"
        )
    tmp.replace(dest)
    print(f"Verified {filename} ({dest.stat().st_size:,} bytes)")
    return dest


def render_wix_fragment(models: list[dict], models_dir: Path) -> str:
    """Emit a WiX v5 fragment that installs every model in MODELSDIR with per-user HKCU KeyPaths."""
    lines = [
        '<?xml version="1.0" encoding="utf-8"?>',
        '<Wix xmlns="http://wixtoolset.org/schemas/v4/wxs">',
        '  <Fragment>',
        '    <ComponentGroup Id="BundledModels" Directory="MODELSDIR">',
    ]
    for idx, entry in enumerate(models):
        model_id = entry["id"]
        filename = entry["filename"]
        comp_id = f"ModelComponent_{model_id}"
        file_id = f"ModelFile_{model_id}"
        guid = str(uuid.uuid5(MODEL_GUID_NAMESPACE, filename)).upper()
        src_path = str((models_dir / filename).resolve())
        lines.append(
            f'      <Component Id="{saxutils.escape(comp_id)}" Guid="{guid}">'
        )
        lines.append(
            f'        <RegistryValue Root="HKCU" Key="Software\\Kindle Thing\\Models"'
            f' Name="{saxutils.escape(filename)}" Type="string"'
            f' Value="{saxutils.escape(entry["sha256"])}" KeyPath="yes" />'
        )
        lines.append(
            f'        <File Id="{saxutils.escape(file_id)}"'
            f' Source="{saxutils.escape(src_path)}"'
            f' Name="{saxutils.escape(filename)}" />'
        )
        if idx == 0:
            lines.append(
                '        <RemoveFolder Id="RemoveModelsDir" Directory="MODELSDIR" On="uninstall" />'
            )
        lines.append("      </Component>")
    lines.extend(
        [
            "    </ComponentGroup>",
            "  </Fragment>",
            "</Wix>",
            "",
        ]
    )
    return "\n".join(lines)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--manifest",
        type=Path,
        default=Path("assets/models/manifest.json"),
        help="Path to models manifest JSON",
    )
    parser.add_argument(
        "--out-dir",
        type=Path,
        required=True,
        help="Directory where verified model files are stored",
    )
    parser.add_argument(
        "--wix-fragment",
        type=Path,
        default=None,
        help="Optional path to emit a WiX v5 BundledModels fragment",
    )
    parser.add_argument(
        "--skip-download",
        action="store_true",
        help="Only validate manifest and emit WiX fragment without downloading (for tests)",
    )
    args = parser.parse_args()

    manifest = json.loads(args.manifest.read_text(encoding="utf-8"))
    models = manifest.get("models", [])
    if not models:
        raise RuntimeError(f"No models listed in {args.manifest}")

    if not args.skip_download:
        for entry in models:
            ensure_model(entry, args.out_dir)

    if args.wix_fragment is not None:
        args.wix_fragment.parent.mkdir(parents=True, exist_ok=True)
        xml = render_wix_fragment(models, args.out_dir)
        args.wix_fragment.write_text(xml, encoding="utf-8")
        print(f"Wrote WiX models fragment: {args.wix_fragment}")

    return 0


if __name__ == "__main__":
    sys.exit(main())
