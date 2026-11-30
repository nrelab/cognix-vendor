#!/usr/bin/env python3
"""Vendor the git dependencies used by the consumer workspace.

Reads the consumer's ``Cargo.lock``, copies the matching Cargo git checkouts
into this repository, regenerates ``MANIFEST.json``/``vendor.toml``/``SOURCES.md``
and the workspace ``members`` list, then rewrites consumer manifests so their
git dependencies point at this repository.

Consumer manifests are edited line-wise rather than parsed and re-serialized:
Cargo.toml files contain comments and formatting that a TOML round-trip would
destroy, and only dependency lines need to change.
"""

import argparse
import glob
import json
import os
import re
import shutil
import sys
import tomllib

SCRIPT_DIR = os.path.dirname(os.path.abspath(__file__))
VENDOR_DIR = os.path.dirname(SCRIPT_DIR)
CARGO_CACHE = os.path.expanduser("~/.cargo/git/checkouts")
DEFAULT_SOURCE_DIR = os.environ.get("SOURCE_DIR", "/workspaces/cognix-dev")
DEFAULT_GIT_URL = os.environ.get(
    "VENDOR_GIT_URL", "https://github.com/nrelab/cognix-vendor.git"
)

LOCK_RE = re.compile(
    r"git\+https://github\.com/warpdotdev/([^?]+?)(?:\.git)?\?[^#]+#([0-9a-f]{40})$"
)

GIT_URL_RE = re.compile(
    r'(git\s*=\s*)(["\'])https://github\.com/warpdotdev/[^"\']*\2'
)
VENDOR_PATH_RE = re.compile(
    r'path\s*=\s*(["\'])(?:\.\./)*cognix-vendor/[^"\']*\1'
)
PIN_INLINE_RES = [
    re.compile(r',\s*(?:rev|tag|branch)\s*=\s*"[^"]*"'),
    re.compile(r'(?:rev|tag|branch)\s*=\s*"[^"]*"\s*,\s*'),
    re.compile(r'(?:rev|tag|branch)\s*=\s*"[^"]*"'),
]
PIN_LINE_RE = re.compile(r"^\s*(?:rev|tag|branch)\s*=")
WORKSPACE_RE = re.compile(r"^\s*\[workspace\]", re.MULTILINE)
MEMBERS_RE = re.compile(r"members\s*=\s*\[[^\]]*\]", re.DOTALL)


def parse_args(argv=None):
    parser = argparse.ArgumentParser(
        description="Vendor warpdotdev git dependencies into this repository."
    )
    parser.add_argument(
        "--source-dir",
        default=DEFAULT_SOURCE_DIR,
        help="consumer workspace to read Cargo.lock/manifests from "
        "(env: SOURCE_DIR, default: %(default)s)",
    )
    parser.add_argument(
        "--vendor-dir",
        default=VENDOR_DIR,
        help="vendor repository root (default: the repository containing this script)",
    )
    parser.add_argument(
        "--consumer-root",
        default=None,
        help="consumer repository root for manifest rewrites and workspace "
        "excludes (default: parent of --vendor-dir)",
    )
    parser.add_argument(
        "--git-url",
        default=DEFAULT_GIT_URL,
        help="git URL consumers should use for vendored crates (env: VENDOR_GIT_URL)",
    )
    parser.add_argument(
        "--dry-run",
        action="store_true",
        help="print planned changes without writing anything",
    )
    return parser.parse_args(argv)


def _vendor_git_sub(git_url):
    def sub(match):
        return f'{match.group(1)}{match.group(2)}{git_url}{match.group(2)}'

    return sub


def rewrite_deps(text, git_url):
    """Point vendored deps at the vendor repo and drop upstream pins."""
    lines = text.splitlines()
    marked = [False] * len(lines)
    for i, line in enumerate(lines):
        if GIT_URL_RE.search(line):
            line = GIT_URL_RE.sub(_vendor_git_sub(git_url), line)
        elif VENDOR_PATH_RE.search(line):
            line = VENDOR_PATH_RE.sub(f'git = "{git_url}"', line)
        else:
            continue
        for pin_re in PIN_INLINE_RES:
            line = pin_re.sub("", line)
        lines[i] = line
        marked[i] = True
    # Drop bare rev/tag/branch lines inside dep tables that had a rewrite.
    out = []
    section_marked = False
    for i, line in enumerate(lines):
        if line.lstrip().startswith("["):
            section_marked = False
        if marked[i]:
            section_marked = True
        if section_marked and PIN_LINE_RE.match(line):
            continue
        out.append(line)
    return "\n".join(out) + "\n"


def package_paths(root):
    paths = {}
    for manifest in glob.glob(os.path.join(root, "**", "Cargo.toml"), recursive=True):
        if os.path.join("target", "") in manifest:
            continue
        try:
            with open(manifest, "rb") as handle:
                data = tomllib.load(handle)
        except (tomllib.TOMLDecodeError, OSError):
            continue
        name = data.get("package", {}).get("name")
        if not name:
            continue
        rel = os.path.relpath(os.path.dirname(manifest), root)
        paths.setdefault(name, rel if rel != "." else "")
    return paths


def read_locked_repos(source_dir):
    """Map vendored repo name -> {sha, packages} from the consumer Cargo.lock."""
    lock_path = os.path.join(source_dir, "Cargo.lock")
    with open(lock_path, "rb") as handle:
        lock = tomllib.load(handle)
    repos = {}
    for pkg in lock["package"]:
        match = LOCK_RE.match(pkg.get("source", ""))
        if not match:
            continue
        name, sha = match.groups()
        entry = repos.setdefault(name, {"sha": sha, "packages": set()})
        entry["packages"].add(pkg["name"])
    return repos


def vendor_repos(repos, vendor_dir, dry_run):
    """Copy cached checkouts into the vendor dir; return the manifest entries."""
    manifest = []
    for name in sorted(repos):
        entry = repos[name]
        sha = entry["sha"]
        candidates = glob.glob(os.path.join(CARGO_CACHE, f"{name}-*", sha[:7]))
        if not candidates:
            raise SystemExit(f"no cached checkout for {name}@{sha[:12]}")
        src = candidates[0]
        dst = os.path.join(vendor_dir, name)

        # Scan the source for package manifests; in a dry run nothing is
        # copied, so scan the cached checkout instead of the destination.
        scan_root = src if dry_run else dst
        if not dry_run:
            if os.path.isdir(dst):
                shutil.rmtree(dst)
            shutil.copytree(
                src,
                dst,
                symlinks=True,
                ignore=shutil.ignore_patterns(".git", ".cargo-ok"),
            )

        found = package_paths(scan_root)
        package_paths_out = {}
        for package in sorted(entry["packages"]):
            sub = found.get(package, "")
            package_paths_out[package] = os.path.join("cognix-vendor", name, sub)
        missing = [p for p in entry["packages"] if p not in found]
        if missing:
            print(f"  warning: manifest not found for {', '.join(missing)} in {name}")
        manifest.append(
            {
                "repo": name,
                "rev": sha,
                "packages": sorted(entry["packages"]),
                "package_paths": package_paths_out,
            }
        )
        print(f"vendored {name:28} {sha[:12]}  packages={len(entry['packages'])}")
    return manifest


def toml_quote(value):
    return '"' + value.replace("\\", "\\\\").replace('"', '\\"') + '"'


def render_manifest_json(manifest):
    return json.dumps(manifest, indent=2) + "\n"


def render_vendor_toml(manifest, git_url):
    lines = [
        "# Vendored sources used as git dependencies by cognix-dev.",
        "# Mirrors MANIFEST.json; regenerate via scripts/vendor_used.py.",
        '# Consumers reference crates as `<package> = { git = "<git_url>" }`.',
        "",
        f'git_url = "{git_url}"',
        "",
    ]
    for item in manifest:
        lines.append("[[vendor]]")
        lines.append(f'repo = {toml_quote(item["repo"])}')
        lines.append(f'rev = {toml_quote(item["rev"])}')
        lines.append("packages = [")
        lines += [f"  {toml_quote(p)}," for p in item["packages"]]
        lines.append("]")
        lines.append("[vendor.package_paths]")
        for package, path in item["package_paths"].items():
            lines.append(f"{toml_quote(package)} = {toml_quote(path)}")
        lines.append("")
    return "\n".join(lines)


def render_sources_md(manifest):
    lines = [
        "# Vendored sources",
        "",
        "Only repositories used as git dependencies by `cognix-dev`.",
        "",
        "| Repo | Revision | Packages |",
        "| --- | --- | --- |",
    ]
    for item in manifest:
        lines.append(
            f"| {item['repo']} | `{item['rev'][:12]}` | "
            f"{', '.join(item['packages'])} |"
        )
    return "\n".join(lines) + "\n"


def write_file(path, content, dry_run, label):
    if dry_run:
        print(f"  would write {label}: {path}")
        return
    with open(path, "w", encoding="utf-8") as handle:
        handle.write(content)


def write_metadata(manifest, vendor_dir, git_url, dry_run):
    write_file(
        os.path.join(vendor_dir, "MANIFEST.json"),
        render_manifest_json(manifest),
        dry_run,
        "MANIFEST.json",
    )
    write_file(
        os.path.join(vendor_dir, "vendor.toml"),
        render_vendor_toml(manifest, git_url),
        dry_run,
        "vendor.toml",
    )
    write_file(
        os.path.join(vendor_dir, "SOURCES.md"),
        render_sources_md(manifest),
        dry_run,
        "SOURCES.md",
    )


def has_nested_workspace(member_dir, vendor_dir):
    """True when the member dir or an ancestor (below the repo root) declares
    its own `[workspace]`, meaning it belongs to an upstream nested workspace."""
    rel = os.path.relpath(member_dir, vendor_dir)
    parts = [] if rel == "." else rel.split(os.sep)
    for i in range(len(parts), 0, -1):
        manifest = os.path.join(vendor_dir, *parts[:i], "Cargo.toml")
        if os.path.isfile(manifest):
            try:
                with open(manifest, encoding="utf-8", errors="replace") as handle:
                    if WORKSPACE_RE.search(handle.read()):
                        return True
            except OSError:
                pass
    return False


def workspace_members(manifest, vendor_dir):
    """Derive `[workspace] members` from MANIFEST.json package paths.

    Only crates without their own upstream workspace are members; crates inside
    nested workspaces (winit, notify, vte, ...) stay resolvable as git
    dependencies but are excluded so cargo commands here do not hit workspace
    conflicts.
    """
    dirs = set()
    for item in manifest:
        for path in item["package_paths"].values():
            rel = path.split("cognix-vendor/", 1)[-1].rstrip("/")
            dirs.add(rel)
    members = []
    for rel in sorted(dirs):
        member_dir = os.path.join(vendor_dir, rel)
        if os.path.isdir(member_dir) and not has_nested_workspace(member_dir, vendor_dir):
            members.append(rel.replace(os.sep, "/"))
    return members


def sync_workspace_members(manifest, vendor_dir, dry_run):
    members = workspace_members(manifest, vendor_dir)
    cargo_toml = os.path.join(vendor_dir, "Cargo.toml")
    with open(cargo_toml, encoding="utf-8") as handle:
        text = handle.read()
    block = "members = [\n" + "".join(f'  "{m}",\n' for m in members) + "]"
    updated = MEMBERS_RE.sub(block, text, count=1)
    if updated == text:
        print("  workspace members already up to date")
        return
    write_file(cargo_toml, updated, dry_run, "workspace members")
    print(f"  updated workspace members ({len(members)} crates)")


def rewrite_consumer_manifests(source_dir, consumer_root, vendor_dir, git_url, dry_run):
    manifests = glob.glob(os.path.join(source_dir, "**", "Cargo.toml"), recursive=True)
    manifests.append(os.path.join(consumer_root, "Cargo.toml"))
    vendor_root = os.path.abspath(vendor_dir) + os.sep
    for path in manifests:
        apath = os.path.abspath(path)
        if "target" in apath.split(os.sep) or apath.startswith(vendor_root):
            continue
        try:
            with open(path, encoding="utf-8") as handle:
                text = handle.read()
        except OSError:
            continue
        updated = rewrite_deps(text, git_url)
        if updated != text:
            write_file(path, updated, dry_run, "manifest")
            print(f"  rewrote deps in {os.path.relpath(path, consumer_root)}")


def ensure_workspace_exclude(consumer_root, dry_run):
    cargo_toml = os.path.join(consumer_root, "Cargo.toml")
    with open(cargo_toml, encoding="utf-8") as handle:
        workspace_manifest = handle.read()
    if 'exclude = ["vendor"]' in workspace_manifest:
        updated = workspace_manifest.replace(
            'exclude = ["vendor"]', 'exclude = ["cognix-vendor"]', 1
        )
    elif 'exclude = ["cognix-vendor"]' not in workspace_manifest:
        updated = workspace_manifest.replace(
            "[workspace]\n", '[workspace]\nexclude = ["cognix-vendor"]\n', 1
        )
    else:
        return
    write_file(cargo_toml, updated, dry_run, "workspace exclude")


def clean_cargo_patches(consumer_root, dry_run):
    config = os.path.join(consumer_root, ".cargo", "config.toml")
    try:
        with open(config, encoding="utf-8") as handle:
            base = handle.read()
    except OSError:
        return
    marker = "# >>> vendored warpdotdev patches >>>"
    updated = base.split(marker)[0].rstrip() + "\n"
    if updated != base:
        write_file(config, updated, dry_run, "cargo config")


def main(argv=None):
    args = parse_args(argv)
    source_dir = os.path.abspath(args.source_dir)
    vendor_dir = os.path.abspath(args.vendor_dir)
    consumer_root = os.path.abspath(
        args.consumer_root if args.consumer_root else os.path.dirname(vendor_dir)
    )

    if not os.path.isfile(os.path.join(source_dir, "Cargo.lock")):
        raise SystemExit(f"Cargo.lock not found under {source_dir}")
    os.makedirs(vendor_dir, exist_ok=True)

    repos = read_locked_repos(source_dir)
    manifest = vendor_repos(repos, vendor_dir, args.dry_run)
    write_metadata(manifest, vendor_dir, args.git_url, args.dry_run)
    sync_workspace_members(manifest, vendor_dir, args.dry_run)
    rewrite_consumer_manifests(
        source_dir, consumer_root, vendor_dir, args.git_url, args.dry_run
    )
    ensure_workspace_exclude(consumer_root, args.dry_run)
    clean_cargo_patches(consumer_root, args.dry_run)

    action = "would vendor" if args.dry_run else "vendored"
    print(f"\n{action} {len(manifest)} repos")


if __name__ == "__main__":
    sys.exit(main())
