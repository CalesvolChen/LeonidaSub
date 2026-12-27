"""Usage: python scripts/repo_stats.py [--repo OWNER/REPO] [--snapshot PATH] [--no-save] [--json]"""

import argparse
import json
import subprocess
from datetime import datetime, timezone
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
DEFAULT_REPO = "Rakanrkk/LeonidaSub"
DEFAULT_SNAPSHOT = ROOT / "target" / "stats" / "latest.json"


def gh_api(endpoint: str, accept: str | None = None):
    cmd = ["gh", "api"]
    if accept:
        cmd.extend(["-H", f"Accept: {accept}"])
    cmd.append(endpoint)
    proc = subprocess.run(cmd, capture_output=True, text=True, encoding="utf-8", errors="replace")
    if proc.returncode != 0:
        raise RuntimeError(f"gh api {endpoint} failed: {proc.stderr.strip()}")
    return json.loads(proc.stdout)


def is_checksum_asset(name: str) -> bool:
    return name == "SHA256SUMS.txt" or name.endswith(".sha256")


def collect_stats(repo_slug: str) -> dict:
    now = datetime.now(timezone.utc)
    repo = gh_api(f"repos/{repo_slug}")
    views = gh_api(f"repos/{repo_slug}/traffic/views")
    clones = gh_api(f"repos/{repo_slug}/traffic/clones")
    paths = gh_api(f"repos/{repo_slug}/traffic/popular/paths")
    referrers = gh_api(f"repos/{repo_slug}/traffic/popular/referrers")
    releases = gh_api(f"repos/{repo_slug}/releases?per_page=100")

    by_pkg: dict[str, int] = {}
    by_meta: dict[str, int] = {}
    rel_rows = []

    for rel in releases:
        pub = rel.get("published_at")
        pub_dt = datetime.fromisoformat(pub.replace("Z", "+00:00")) if pub else None
        hours = (now - pub_dt).total_seconds() / 3600.0 if pub_dt else 0.0
        assets = {a["name"]: a["download_count"] for a in rel.get("assets", [])}
        pkg_dl = sum(v for k, v in assets.items() if not is_checksum_asset(k))
        meta_dl = sum(v for k, v in assets.items() if is_checksum_asset(k))
        for name, count in assets.items():
            bucket = by_meta if is_checksum_asset(name) else by_pkg
            bucket[name] = bucket.get(name, 0) + count
        rel_rows.append(
            {
                "tag": rel["tag_name"],
                "published_at": pub,
                "hours_live": round(hours, 2),
                "pkg_dl": pkg_dl,
                "meta_dl": meta_dl,
                "pkg_per_hour": round(pkg_dl / hours, 2) if hours > 0 else 0.0,
                "assets": assets,
            }
        )

    return {
        "fetched_at_utc": now.isoformat(),
        "repo": {
            "full_name": repo["full_name"],
            "stars": repo["stargazers_count"],
            "forks": repo["forks_count"],
            "open_issues": repo["open_issues_count"],
            "pushed_at": repo["pushed_at"],
        },
        "views_14d": {
            "count": views.get("count", 0),
            "uniques": views.get("uniques", 0),
            "daily": [
                {"date": v["timestamp"][:10], "count": v["count"], "uniques": v["uniques"]}
                for v in views.get("views", [])
            ],
        },
        "clones_14d": {
            "count": clones.get("count", 0),
            "uniques": clones.get("uniques", 0),
            "daily": [
                {"date": c["timestamp"][:10], "count": c["count"], "uniques": c["uniques"]}
                for c in clones.get("clones", [])
            ],
        },
        "downloads": {
            "pkg_total": sum(by_pkg.values()),
            "meta_total": sum(by_meta.values()),
            "grand_total": sum(by_pkg.values()) + sum(by_meta.values()),
            "by_pkg": dict(sorted(by_pkg.items(), key=lambda x: -x[1])),
            "by_meta": dict(sorted(by_meta.items(), key=lambda x: -x[1])),
        },
        "releases": rel_rows,
        "popular_referrers": referrers,
        "popular_paths": paths,
    }


def fmt_delta(cur: int, prev: int | None) -> str:
    if prev is None:
        return str(cur)
    diff = cur - prev
    sign = "+" if diff >= 0 else ""
    return f"{cur} ({sign}{diff})"


def render_summary(cur: dict, prev: dict | None) -> str:
    p_repo = prev["repo"] if prev else {}
    p_dl = prev["downloads"] if prev else {}
    p_by_pkg = p_dl.get("by_pkg", {})
    p_rels = {r["tag"]: r for r in prev.get("releases", [])} if prev else {}

    lines = [
        f"Repo: {cur['repo']['full_name']} @ {cur['fetched_at_utc']}",
        (
            f"Stars: {fmt_delta(cur['repo']['stars'], p_repo.get('stars'))} | "
            f"Forks: {fmt_delta(cur['repo']['forks'], p_repo.get('forks'))} | "
            f"Open Issues: {fmt_delta(cur['repo']['open_issues'], p_repo.get('open_issues'))}"
        ),
        (
            f"Downloads (packages): {fmt_delta(cur['downloads']['pkg_total'], p_dl.get('pkg_total'))} | "
            f"Checksums: {fmt_delta(cur['downloads']['meta_total'], p_dl.get('meta_total'))} | "
            f"Views 14d: {cur['views_14d']['count']} ({cur['views_14d']['uniques']} uniques)"
        ),
        "\nPackages:",
    ]
    for name, count in cur["downloads"]["by_pkg"].items():
        lines.append(f"  {name}: {fmt_delta(count, p_by_pkg.get(name))}")

    lines.append("\nLatest releases:")
    for rel in cur["releases"][:5]:
        p_rel = p_rels.get(rel["tag"], {})
        lines.append(
            f"  {rel['tag']}: pkg={fmt_delta(rel['pkg_dl'], p_rel.get('pkg_dl'))} "
            f"meta={fmt_delta(rel['meta_dl'], p_rel.get('meta_dl'))} "
            f"rate={rel['pkg_per_hour']}/h ({rel['hours_live']}h)"
        )

    lines.append("\nRecent daily traffic (UTC):")
    for day in cur["views_14d"]["daily"][-5:]:
        lines.append(f"  {day['date']}: views={day['count']} uniques={day['uniques']}")

    lines.append("\nTop referrers:")
    for ref in cur["popular_referrers"][:8]:
        lines.append(f"  {ref['referrer']}: views={ref['count']} uniques={ref['uniques']}")
    return "\n".join(lines)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo", default=DEFAULT_REPO)
    parser.add_argument("--snapshot", type=Path, default=DEFAULT_SNAPSHOT)
    parser.add_argument("--no-save", action="store_true")
    parser.add_argument("--json", action="store_true")
    args = parser.parse_args()

    prev = None
    if args.snapshot.exists():
        prev = json.loads(args.snapshot.read_text(encoding="utf-8"))

    cur = collect_stats(args.repo)
    if args.json:
        print(json.dumps({"current": cur, "previous": prev}, ensure_ascii=False, indent=2))
    else:
        print(render_summary(cur, prev))

    if not args.no_save:
        args.snapshot.parent.mkdir(parents=True, exist_ok=True)
        args.snapshot.write_text(json.dumps(cur, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
