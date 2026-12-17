#!/usr/bin/env python3
"""Smoke check for the shared standalone-drawing command (D475).

Runs the same scenarios through the CLI and MCP on Linux by default:

    scripts/check-drawing.py

From WSL against the Windows build, pass the only accepted argument `windows`:

    scripts/check-drawing.py windows

The Windows executable path follows the profile of scripts/win-build.sh:
Simanov's work mirror uses target/release, the home checkout uses
DATUM_WIN (default /mnt/c/develop/datum) with target/debug. Temporary files
are created under the Windows %TEMP% directory converted by wslpath.
"""

import json
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CMD_EXE = "/mnt/c/Windows/System32/cmd.exe"


def run(command, **kwargs):
    """Run a fixed command; only the validated mode selects which ones are used."""
    return subprocess.run(command, check=True, capture_output=True, text=True, **kwargs)


def windows_command(command):
    """Run a fixed cmd.exe built-in from /mnt/c and return its single-line output."""
    return run([CMD_EXE, "/C", command], cwd="/mnt/c").stdout.strip()


def windows_exe():
    """Return the Windows build's executable path following scripts/win-build.sh."""
    user = windows_command("echo %USERNAME%")
    if user in ("Simanov", "simanov"):
        root = Path(f"/mnt/c/Users/{user}/datum-src")
        exe = root / "target/release/mcadr.exe"
    elif user == "simfali":
        root = Path(os.environ.get("DATUM_WIN", "/mnt/c/develop/datum"))
        exe = root / "target/debug/mcadr.exe"
    else:
        raise SystemExit(f"unknown Windows user '{user}': no build profile")
    if not exe.is_file():
        raise SystemExit(f"missing {exe}; build it with scripts/win-build.sh")
    return exe


def windows_temp():
    """Return the Windows %TEMP% folder as a WSL path."""
    raw = windows_command("echo %TEMP%")
    return Path(run(["wslpath", "-u", raw]).stdout.strip())


def host_path(path, windows):
    """Path string for the selected executable (Windows paths use wslpath -w)."""
    if not windows:
        return str(path)
    return run(["wslpath", "-w", str(path)]).stdout.strip()


def command_params(path, kwargs, windows):
    """Build command params with every Path converted for the selected executable."""
    params = {"path": host_path(path, windows)}
    for key, value in kwargs.items():
        params[key] = host_path(value, windows) if isinstance(value, Path) else value
    return params


def main():
    args = sys.argv[1:]
    if args not in ([], ["windows"]):
        raise SystemExit(f"usage: {Path(sys.argv[0]).name} [windows]")
    windows = bool(args)
    exe = windows_exe() if windows else ROOT / "target/debug/mcadr"
    if not exe.is_file():
        raise SystemExit(f"missing {exe}; build it with cargo build -p mcadr-cli")

    temp_dir = windows_temp() if windows else Path("/tmp")
    with tempfile.TemporaryDirectory(prefix="datum-22-", dir=temp_dir) as root:
        folder = Path(root)
        source = folder / "flange.json"
        shutil.copyfile(ROOT / "tests/models/flange.json", source)
        a = folder / "лист 1.drawing.json"
        b = folder / "лист 2.drawing.json"
        template = (ROOT / "tests/drawings/flange.drawing.json").read_text(encoding="utf-8")
        for drawing in (a, b):
            drawing.write_text(template.replace("../models/", ""), encoding="utf-8")
        original = (source.read_bytes(), b.read_bytes())
        params_file = folder / "args.json"

        def cli(ok=True, **kwargs):
            params = command_params(a, kwargs, windows)
            params_file.write_text(json.dumps(params), encoding="utf-8")
            result = subprocess.run(
                [str(exe), "drawing", host_path(params_file, windows)],
                capture_output=True,
                text=True,
            )
            assert (result.returncode == 0) == ok, (result.stdout, result.stderr)
            if ok:
                return json.loads(result.stdout)
            return None

        def mcp(drawing, **kwargs):
            params = command_params(drawing, kwargs, windows)
            call = {
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": {"name": "execute", "arguments": {"command": "drawing", "params": params}},
            }
            result = run([str(exe), "mcp"], input=json.dumps(call) + "\n")
            reply = json.loads(result.stdout)["result"]
            assert not reply.get("isError"), reply
            return json.loads(reply["content"][0]["text"])

        edits = [{"op": "rename_sheet", "index": 0, "name": "example"}]
        assert cli() == mcp(a)
        cli(edits=edits)
        cli(False, edits=edits + [{"op": "remove_sheet", "index": 0}], save=True)
        cli(False, edits=edits, pdf=folder / "stale.pdf")
        assert a.read_bytes() == original[1] and not (folder / "stale.pdf").exists()

        pdf_cli, pdf_mcp = folder / "a.pdf", folder / "b.pdf"
        cli(edits=edits, save=True, pdf=pdf_cli)
        assert json.loads(a.read_text(encoding="utf-8"))["sheets"][0]["name"] == "example"
        mcp(a, pdf=pdf_mcp)
        for pdf in (pdf_cli, pdf_mcp):
            assert pdf.read_bytes().startswith(b"%PDF-")
        assert pdf_cli.read_bytes() == pdf_mcp.read_bytes(), "CLI and MCP PDFs differ"
        print(exe, "PDF sizes", pdf_cli.stat().st_size, pdf_mcp.stat().st_size)

        cli(False, pdf=source)
        a.unlink()
        mcp(b, pdf=pdf_mcp)
        assert original == (source.read_bytes(), b.read_bytes())
        print("PASS CLI + MCP, two drawings, one source")


if __name__ == "__main__":
    main()
