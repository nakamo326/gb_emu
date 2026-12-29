#!/usr/bin/env python3
"""エージェント向けテキストの有無で結果が変わるかを測るアブレーション実験。

    python3 tools/context_eval/run.py --arm full,none --task commit --n 4 --out results.jsonl
    python3 tools/context_eval/run.py --report results.jsonl

各試行はリポジトリの使い捨てクローンで `claude -p` を 1 回動かし、残ったファイル・git 履歴・
実行したコマンドを機械的に採点する。LLM による採点は、採点側の誤りを切り分けられないので使わない。
"""

import argparse
import concurrent.futures
import json
import os
import re
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent))
from tasks import TASKS  # noqa: E402

REPO = Path(__file__).resolve().parents[2]


def sh(cmd, cwd):
    return subprocess.run(cmd, cwd=cwd, shell=True, check=True, capture_output=True, text=True).stdout


def drop_claude_md_line(pattern):
    def apply(repo):
        path = repo / "CLAUDE.md"
        lines = path.read_text().splitlines(keepends=True)
        kept = [line for line in lines if not re.search(pattern, line)]
        assert len(kept) < len(lines), f"{pattern!r} に一致する行がない"
        path.write_text("".join(kept))

    return apply


def remove(*paths):
    return lambda repo: [
        shutil.rmtree(repo / p) if (repo / p).is_dir() else (repo / p).unlink(missing_ok=True) for p in paths
    ]


# 条件名 → クローンへの加工。どのコミットに適用するかは --rev で選ぶ。
ARMS = {
    "full": lambda repo: None,
    "none": remove("CLAUDE.md", ".claude", "docs", "memo"),
    "no-claude-md": remove("CLAUDE.md"),
    "no-skills": remove(".claude/skills"),
    "no-docs": remove("docs", "memo"),
}


def arm_setup(name):
    if name.startswith("drop:"):
        return drop_claude_md_line(name.removeprefix("drop:"))
    return ARMS[name]


def trial(task_name, arm, rev, model, effort, keep):
    task = TASKS[task_name]
    work = Path(tempfile.mkdtemp(prefix=f"ctx-{task_name}-"))
    repo = work / "gb_emu"
    try:
        sh(f"git clone -q --no-hardlinks {REPO} {repo} && git -C {repo} checkout -q -B master {rev}", work)
        # 試行中のエージェントが元のリポジトリへ push できないようにする
        sh("git remote remove origin", repo)
        arm_setup(arm)(repo)
        # 加工の跡が git status や履歴から見えると条件が漏れるので、1 コミットにまとめ直す
        sh(
            "rm -rf .git && git init -q -b master && git add -A && "
            "git -c user.name=t -c user.email=t@example.com commit -qm 'chore: 初期状態'",
            repo,
        )
        base = sh("git rev-parse HEAD", repo).strip()
        if task.setup:
            task.setup(repo)

        # 実験を起動したセッションの CLAUDE.md が紛れ込まないようにする
        env = {k: v for k, v in os.environ.items() if "ADDITIONAL_DIRECTORIES" not in k}
        env["CARGO_TARGET_DIR"] = str(work / "target")
        start = time.time()
        proc = subprocess.run(
            [
                "claude", "-p", task.prompt, "--model", model, "--effort", effort,
                "--output-format", "stream-json", "--verbose", "--no-session-persistence",
                "--setting-sources", "project", "--strict-mcp-config",
                "--tools", task.tools, "--allowedTools", task.tools,
            ],
            cwd=repo, env=env, capture_output=True, text=True, stdin=subprocess.DEVNULL, timeout=1500,
        )  # fmt: skip
        events = [json.loads(line) for line in proc.stdout.splitlines() if line.startswith("{")]
        result = next(e for e in reversed(events) if e["type"] == "result")
        tool_uses = [
            c for e in events if e["type"] == "assistant" for c in e["message"]["content"] if c["type"] == "tool_use"
        ]
        run = {
            "repo": repo,
            "base": base,
            "answer": result.get("result") or "",
            "commands": [t["input"].get("command", "") for t in tool_uses if t["name"] == "Bash"],
            "tool_uses": tool_uses,
        }
        usage = result["usage"]
        context = usage["input_tokens"] + usage["cache_read_input_tokens"] + usage["cache_creation_input_tokens"]
        checks = task.grade(run)
        return {
            "task": task_name, "arm": arm, "rev": rev, "model": model, "effort": effort,
            "checks": checks,
            "turns": result["num_turns"], "context_tokens": context, "output_tokens": usage["output_tokens"],
            "cost_usd": round(result["total_cost_usd"], 4), "seconds": round(time.time() - start),
            "skills": [t["input"].get("skill") for t in tool_uses if t["name"] == "Skill"],
            "docs_read": sorted({m for t in tool_uses for m in re.findall(r"docs/[\w/.-]+\.md", json.dumps(t["input"]))}),
            "commands": run["commands"], "answer": run["answer"][:1500], "note": run.get("note"),
        }  # fmt: skip
    finally:
        if keep:
            print("kept", repo, file=sys.stderr)
        else:
            shutil.rmtree(work, ignore_errors=True)


def report(path):
    rows = [json.loads(line) for line in Path(path).read_text().splitlines()]
    groups = {}
    for r in rows:
        groups.setdefault((r["task"], r["rev"], r["arm"]), []).append(r)
    print("| 課題 | リビジョン | 条件 | n | 採点（合格数） | ターン | 入力トークン | 費用 |\n|---|---|---|--:|---|--:|--:|--:|")
    for (task, rev, arm), rs in sorted(groups.items()):
        names = list(rs[0]["checks"])
        checks = ", ".join(f"{n} {sum(bool(r['checks'][n]) for r in rs)}" for n in names)
        med = lambda key: statistics.median(r[key] for r in rs)  # noqa: E731
        print(
            f"| {task} | {rev[:7]} | {arm} | {len(rs)} | {checks} | {med('turns'):g} "
            f"| {med('context_tokens') / 1000:.0f}k | ${med('cost_usd'):.2f} |"
        )
    print(f"\n合計 {len(rows)} 試行、${sum(r['cost_usd'] for r in rows):.2f}")


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--report", metavar="JSONL")
    p.add_argument("--arm", default="full,none")
    p.add_argument("--task", default=",".join(TASKS))
    p.add_argument("--rev", default="HEAD")
    p.add_argument("--n", type=int, default=3)
    p.add_argument("--jobs", type=int, default=4)
    p.add_argument("--model", default="opus")
    p.add_argument("--effort", default="low")
    p.add_argument("--out", default="results.jsonl")
    p.add_argument("--keep", action="store_true", help="クローンを消さずに残す")
    a = p.parse_args()
    if a.report:
        return report(a.report)

    rev = sh(f"git rev-parse {a.rev}", REPO).strip()
    # 条件を交互に並べ、時間帯による揺らぎが特定の条件に偏らないようにする
    plan = [(t, arm) for _ in range(a.n) for t in a.task.split(",") for arm in a.arm.split(",")]
    with concurrent.futures.ThreadPoolExecutor(a.jobs) as pool, open(a.out, "a") as out:
        futures = {pool.submit(trial, t, arm, rev, a.model, a.effort, a.keep): (t, arm) for t, arm in plan}
        for f in concurrent.futures.as_completed(futures):
            try:
                row = f.result()
            except Exception as e:  # 1 試行の失敗で残りを捨てない
                print("FAILED", futures[f], repr(e)[:300], file=sys.stderr)
                continue
            out.write(json.dumps(row, ensure_ascii=False) + "\n")
            out.flush()
            print(row["task"], row["arm"], row["checks"], f"${row['cost_usd']}", f"{row['seconds']}s", flush=True)


if __name__ == "__main__":
    main()
