#!/usr/bin/env python3
"""Generate QuickJS run-test262 shard config files from a test262 checkout."""
import argparse
from pathlib import Path

from run_t262_d8_fast import collect_tests


def load_features(root: Path) -> list[str]:
    feats_file = root / "features.txt"
    if not feats_file.is_file():
        raise FileNotFoundError(f"Missing {feats_file}")
    feats = set()
    for line in feats_file.read_text("utf-8", errors="replace").splitlines():
        name = line.split("#", 1)[0].strip()
        if name:
            feats.add(name)
    return sorted(feats)


def main():
    ap = argparse.ArgumentParser(
        description="Generate QuickJS run-test262 shard configs dynamically."
    )
    ap.add_argument("--root", required=True, help="Path to tc39/test262 checkout")
    ap.add_argument(
        "--out-dir",
        required=True,
        help="Output directory for shard configs and reports",
    )
    ap.add_argument(
        "--shards", type=int, default=4, help="Number of shards (default: 4)"
    )
    args = ap.parse_args()

    if args.shards < 1:
        raise ValueError("--shards must be >= 1")

    root = Path(args.root).resolve()
    out_dir = Path(args.out_dir).resolve()
    out_dir.mkdir(parents=True, exist_ok=True)

    features = load_features(root)
    files = collect_tests(root)
    errorfile = out_dir / "qjs_empty_errors.txt"
    errorfile.touch(exist_ok=True)

    header_common = [
        "[config]",
        "style=new",
        "nostrict=yes",
        "strict=yes",
        "mode=both",
        "async=yes",
        "module=yes",
        "verbose=yes",
        f"harnessdir={root / 'harness'}",
        f"errorfile={errorfile}",
    ]

    for k in range(args.shards):
        shard_tests = [str(root / rel) for rel in files[k::args.shards]]
        lines = [
            *header_common,
            f"reportfile={out_dir / f'qjs_shard_{k}.txt'}",
            "",
            "[features]",
            *features,
            "",
            "[exclude]",
            "",
            "[tests]",
            *shard_tests,
            "",
        ]
        conf_path = out_dir / f"qjs_shard_{k}.conf"
        conf_path.write_text("\n".join(lines), encoding="utf-8")
        print(f"Wrote {conf_path} ({len(shard_tests)} tests)")


if __name__ == "__main__":
    main()
