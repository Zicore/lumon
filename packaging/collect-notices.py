"""Refresh the Windows and Linux distributions' checked-in third-party notices.

Run after cargo fetch and dotnet restore sidecars/sensors/MonSensors.csproj.
Only dependency metadata/licences and public upstream sources are copied.
Python is needed for refreshing these files, not for building a distribution.
"""

import hashlib
import json
import os
import re
from pathlib import Path
import subprocess
import urllib.request
import xml.etree.ElementTree as ET

ROOT = Path(__file__).resolve().parents[1]
OUT = ROOT / "packaging/third-party"
OUT.mkdir(exist_ok=True)


def download(url):
    with urllib.request.urlopen(url, timeout=90) as response:
        return response.read()


def write(name, text):
    text = "\n".join(line.rstrip() for line in text.splitlines()).rstrip() + "\n"
    (OUT / name).write_text(text, encoding="utf-8", newline="\n")


def distribution_packages(target, programs):
    metadata = json.loads(subprocess.check_output([
        "cargo", "metadata", "--locked", "--offline", "--format-version", "1",
        "--filter-platform", target,
    ], cwd=ROOT))
    nodes = {n["id"]: n for n in metadata["resolve"]["nodes"]}
    packages = {p["id"]: p for p in metadata["packages"]}
    workspace = {packages[key]["name"]: key for key in metadata["workspace_members"]}
    pending = [workspace[name] for name in programs]
    included = {}
    while pending:
        package = pending.pop()
        if package in included:
            continue
        included[package] = packages[package]
        pending.extend(d["pkg"] for d in nodes[package]["deps"]
                       if any(k["kind"] != "dev" for k in d["dep_kinds"]))
    return included


# Follow each platform's own dependency edges, then include shared licences once.
common = ("mon-desktop", "mon-remote-plugin", "mon-agents-plugin")
packages = distribution_packages("x86_64-pc-windows-msvc", (*common, "mon-cli", "mon-collectord"))
packages.update(distribution_packages("x86_64-unknown-linux-gnu", (*common, "mon-runner")))
sections = ["Third-party Rust dependencies of the Windows and Linux distributions.\n"
            "Includes build dependencies; some may not contribute runtime code.\n"
            "Where a licence offers alternatives, the MIT or Apache-2.0 option is used.\n"]
upstream_licences = {}
for p in sorted(packages.values(), key=lambda p: (p["name"], p["version"])):
    directory = Path(p["manifest_path"]).parent
    # Crates under vendor/ are published crates with a local patch ([patch.crates-io]).
    vendored = directory.is_relative_to(ROOT / "vendor")
    if not (p["source"] or vendored):
        continue
    files = sorted(f for f in directory.rglob("*") if f.is_file() and
                   (f.name.lower().startswith(("license", "licence", "copying", "notice"))
                    or (f.parent.name == "fonts" and f.suffix == ".txt")))
    header = (f"\n{'=' * 72}\n{p['name']} {p['version']}\n"
              f"Licence: {p['license']}\n"
              f"Source: https://crates.io/crates/{p['name']}/{p['version']}\n")
    if vendored:
        header += f"Modified: patched locally in {directory.relative_to(ROOT).as_posix()}\n"
    sections.append(header)
    for f in files:
        sections.append(f"\n--- {f.relative_to(directory).as_posix()} ---\n" +
                        f.read_text(encoding="utf-8-sig"))
    # Some workspace crates omit the shared licence from their .crate archive.
    # Retrieve it from the precise source commit recorded by cargo, not HEAD.
    if not files or p["name"] == "epaint_default_fonts":
        repo = re.search(r"github.com/([^/]+/[^/]+)", p["repository"])[1].removesuffix(".git")
        revision = json.loads((directory / ".cargo_vcs_info.json").read_text())["git"]["sha1"]
        # egui's published VCS commit is no longer reachable upstream; the
        # official version tag retains the release's shared MIT/Apache texts.
        if repo == "emilk/egui":
            revision = "0.37.0"
        key = (repo, revision)
        if key not in upstream_licences:
            print("Reading upstream licences:", repo, revision, flush=True)
            tree = json.loads(download(f"https://api.github.com/repos/{repo}/git/trees/{revision}"))
            texts = []
            for entry in tree["tree"]:
                if entry["type"] == "blob" and entry["path"].lower().startswith(("license", "copying", "notice")):
                    url = f"https://raw.githubusercontent.com/{repo}/{revision}/{entry['path']}"
                    texts.append(url + "\n" + download(url).decode("utf-8-sig"))
            if not texts:
                raise RuntimeError(f"No upstream licence for {p['name']}")
            upstream_licences[key] = texts
        sections.extend(upstream_licences[key])
write("RUST-NOTICES.txt", "\n".join(sections))

nuget = Path(os.environ.get("NUGET_PACKAGES", Path.home() / ".nuget/packages"))
lock = json.loads((ROOT / "sidecars/sensors/packages.lock.json").read_text())
names = {"LibreHardwareMonitorLib", "BlackSharp.Core", "DiskInfoToolkit", "HidSharp",
         "Mono.Posix.NETStandard", "RAMSPDToolkit-NDD", "System.CodeDom",
         "System.IO.Ports", "System.Management", "System.Threading.AccessControl"}
sections = ["Sensor dependencies, unmodified NuGet binaries.\n"]
for name, p in lock["dependencies"]["net9.0-windows7.0"].items():
    if name not in names:
        continue
    directory = nuget / name.lower() / p["resolved"]
    tree = ET.parse(directory / (name.lower() + ".nuspec"))
    fields = {e.tag.split("}")[-1]: e for e in tree.getroot().iter()}
    sections.append(f"\n{name} {p['resolved']}\n"
                    f"Package: https://www.nuget.org/packages/{name}/{p['resolved']}\n"
                    f"Copyright: {fields['copyright'].text}\n")
    repo = fields.get("repository")
    if repo is not None:
        sections.append(f"Source: {repo.get('url')}/tree/{repo.get('commit')}\n")
    for f in sorted(directory.iterdir()):
        if f.is_file() and f.name.lower().startswith(("license", "copying", "third-party", "notice")):
            sections.append(f"\n--- {f.name} ---\n" + f.read_text(encoding="utf-8-sig"))
write("SENSOR-NOTICES.txt", "\n".join(sections))

base = "https://raw.githubusercontent.com/"
texts = {
    "MPL-2.0.txt": "LibreHardwareMonitor/LibreHardwareMonitor/3d331e3370efb858411f19511373eff65a218701/LICENSE",
    "LGPL-2.1.txt": "namazso/PawnIO.Modules/0.2.2/COPYING",
    "DOTNET-MIT.txt": "dotnet/runtime/v10.0.3/LICENSE.TXT",
    "MONO-LICENSE.txt": "mono/mono/mono-5.10.0.160/LICENSE",
}
for name, path in texts.items():
    write(name, download(base + path).decode("utf-8-sig"))

# Complete upstream modules, headers, compiler source RPM and build workflow.
# All twelve LHM resource binaries match the official 0.2.2 release byte for byte.
# LHM's resource README still says 0.1.6 and must not be used as the version source.
sources = []
for revision in ("0.2.2",):
    url = f"https://codeload.github.com/namazso/PawnIO.Modules/zip/{revision}"
    data = download(url)
    name = f"PawnIO.Modules-{revision}.zip"
    (OUT / name).write_bytes(data)
    sources.append(f"{name}\nSource: {url}\nSHA-256: {hashlib.sha256(data).hexdigest()}\n")
write("SOURCES.txt", "\n".join(sources))
for source, name in (("Cargo.lock", "Cargo.lock.sha256"),
                     ("sidecars/sensors/packages.lock.json", "packages.lock.sha256")):
    write(name, hashlib.sha256((ROOT / source).read_text(encoding="utf-8").encode()).hexdigest() + "\n")
print("Third-party notices refreshed in packaging/third-party")
