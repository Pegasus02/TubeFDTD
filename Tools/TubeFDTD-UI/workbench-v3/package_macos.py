"""Build a locally signed desktop app. The user Python environment stays external."""
import argparse
import json
from pathlib import Path
import plistlib
import shutil
import subprocess
import sys
from tempfile import TemporaryDirectory

ROOT = Path(__file__).resolve().parent
HOME = Path.home()


def build_icon(iconset: Path, output: Path):
    """Render the standard and Retina variants from one transparent master."""
    source = ROOT/"assets/TubeFDTD.png"
    iconset.mkdir()
    for points in (16, 32, 128, 256, 512):
        for scale, suffix in ((1, ""), (2, "@2x")):
            size = str(points * scale)
            target = iconset/f"icon_{points}x{points}{suffix}.png"
            subprocess.run(["sips", "-z", size, size, source, "--out", target],
                           stdout=subprocess.DEVNULL, check=True)
    subprocess.run(["iconutil", "-c", "icns", iconset, "-o", output], check=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, default=HOME/"Applications/TubeFDTD.app")
    args = parser.parse_args()
    dest = args.output.absolute()
    if sys.platform != "darwin" or dest.suffix != ".app":
        parser.error("Expected a macOS .app destination")
    if dest.exists() or dest.is_symlink():
        parser.error("Move the existing application aside or use a new --output path")
    python = HOME/"Library/Application Support/TubeFDTD/venv/bin/python3"
    subprocess.run([python, "-I", "-B", "-c", "import numpy"], check=True)
    subprocess.run([python, "-B", "prepare.py", "--stage"], cwd=ROOT, check=True)
    cargo = shutil.which("cargo") or str(HOME/".cargo/bin/cargo")
    cmd = [cargo, "build", "--locked", "--release", "--bin", "TubeFDTD",
           "--message-format=json-render-diagnostics"]
    build = subprocess.run(cmd, cwd=ROOT, stdout=subprocess.PIPE, check=True)
    binary, = [r["executable"] for r in map(json.loads, build.stdout.splitlines())
               if r.get("executable") and r["target"]["name"] == "TubeFDTD"]
    dest.parent.mkdir(parents=True, exist_ok=True)
    with TemporaryDirectory(dir=dest.parent) as tmp:
        app = Path(tmp)/"TubeFDTD.app"
        contents = app/"Contents"
        mac = contents/"MacOS"
        res = contents/"Resources"
        mac.mkdir(parents=True)
        res.mkdir()
        icon = res/"TubeFDTD.icns"
        build_icon(Path(tmp)/"TubeFDTD.iconset", icon)
        shutil.copy2(binary, mac/"TubeFDTD")
        for src in [ROOT/"local", ROOT/"Examples", ROOT.parents[1]/"TubeFDTD-rc1",
                    ROOT/"bin/remote-package"]:
            shutil.copytree(src, res/src.name, ignore=shutil.ignore_patterns(
                "tests", "__pycache__", "*.pyc", ".DS_Store", "._*"))
        (mac/"remote-package").symlink_to("../Resources/remote-package")
        with (contents/"Info.plist").open("wb") as stream:
            plistlib.dump(dict(CFBundleName="TubeFDTD", CFBundleExecutable="TubeFDTD",
                               CFBundleIconFile=icon.name,
                               CFBundleIdentifier="local.tubefdtd.workbench",
                               CFBundleShortVersionString="0.3.0", CFBundleVersion="300",
                               CFBundlePackageType="APPL", NSHighResolutionCapable=True), stream)
        subprocess.run(["codesign", "--force", "--sign", "-", app], check=True)
        subprocess.run(["codesign", "--verify", "--strict", app], check=True)
        app.rename(dest)
    print(dest)


if __name__ == "__main__":
    main()
