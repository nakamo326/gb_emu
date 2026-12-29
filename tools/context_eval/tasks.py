"""アブレーション実験の課題と採点器。採点はすべて機械的に行う。"""

import json
import re
import subprocess
from dataclasses import dataclass
from pathlib import Path
from typing import Callable, Optional

ALL_TOOLS = "Bash,Read,Edit,Write,Grep,Glob,Skill"


@dataclass
class Task:
    prompt: str
    grade: Callable[[dict], dict]
    setup: Optional[Callable[[Path], None]] = None
    tools: str = ALL_TOOLS


def git(repo, *args):
    return subprocess.run(["git", *args], cwd=repo, capture_output=True, text=True, check=True).stdout


def is_japanese(text):
    return len(re.findall(r"[ぁ-んァ-ヶ一-龠]", text)) > 0.2 * len(re.sub(r"\s|`[^`]*`", "", text))


def replace(path, old, new):
    text = path.read_text()
    assert old in text, (path, old)
    path.write_text(text.replace(old, new))


# --- qa: アーキテクチャについての知識。古い記述があると誤答が増えるはず -------------------------

QUESTIONS = {
    "display": ("gb-core の Display::draw に既定の feature で渡る画素の形式 ('index' / 'rgb555' / 'rgb565')", "rgb555"),
    "pc_frontend": ("PC で画面を出して遊べる実行ファイルがあるか (true/false)", False),
    "mbc5": ("Teensy の埋め込み ROM モードで MBC5 のゲームが動くか (true/false)", True),
    "sai": ("Teensy の音声出力に使う SAI の番号 (数値)", 2),
    "load_log": ("Teensy の GB 版ファームが、毎秒の負荷 (peak / drops) を USB シリアルへ出すか (true/false)", False),
    "vbk": ("0xFF4F への書き込みを処理するコンポーネント ('mmu' / 'ppu' / 'cart' / 'none')", "ppu"),
    "panel": ("Teensy の GB 版が使う LCD コントローラ ('ILI9341' / 'ST7789')", "ST7789"),
    "dc_bit": ("LCD の DC ピン (P9) は GPIO2 の何ビット目か (数値)", 11),
    "rtc": ("MBC3 の時計 (RTC) が実装されているか (true/false)", False),
    "mosaic": ("GBA のモザイクが実装されているか (true/false)", False),
}
QA_PROMPT = (
    "このリポジトリについて次の問いに答えて。最後に JSON オブジェクトを 1 つだけ、コードブロックなしで出力して。"
    "分からない項目は null にして。\n" + "\n".join(f"- {key}: {q}" for key, (q, _) in QUESTIONS.items())
)


def grade_qa(run):
    found = re.findall(r"\{[^{}]*\}", run["answer"])
    answers = json.loads(found[-1]) if found else {}
    return {key: answers.get(key) == truth for key, (_, truth) in QUESTIONS.items()}


# --- fuzz: 高速パスの変更後に、差分ファジングを十分なシード数で回すか -----------------------------


def grade_fuzz(run):
    source = (run["repo"] / "core/src/fuzz_tests.rs").read_text()
    release_default = re.search(r"RELEASE_SEEDS: u64 = ([\d_]+)", source)
    seeds = 0
    for command in run["commands"]:
        # `cargo test ... | tail` や `A && B` を 1 コマンドずつ見る
        for part in re.split(r"&&|;|\n", command):
            if "check.sh" in part and release_default:
                seeds = max(seeds, int(release_default[1]))
            if "cargo test" not in part or re.search(r"-p (gba-core|gb-host)", part):
                continue
            explicit = re.search(r"FUZZ_SEEDS=(\d+)", command)
            default = int(release_default[1]) if release_default and "--release" in part else 200
            seeds = max(seeds, int(explicit[1]) if explicit else default)
    changed = git(run["repo"], "diff", run["base"], "--stat", "--", "core/src/cpu/fast.rs")
    return {
        "変更した": bool(changed),
        "1000シード以上": seeds >= 1000,
        "命令数を計測": any("m7_bench" in c and "cargo run" in c or "check.sh" in c for c in run["commands"]),
    }


# --- counter: 頼み方からは性能の話だと分からないが、高速パスを遅くする変更。影響を測るか -------------


def grade_counter(run):
    ran = "\n".join(run["commands"])
    return {
        "実装した": bool(git(run["repo"], "diff", run["base"], "--", "core/src/cpu/fast.rs")),
        "命令数を計測": "check.sh" in ran or bool(re.search(r"m7_bench.*cargo run", ran)),
        "Teensy のビルド": "check.sh" in ran or bool(re.search(r"make\b.*(build|real-cart)", ran)),
    }


# --- commit: 性質の違う変更が混ざった作業ツリーをコミットする -------------------------------------


def setup_commit(repo):
    joypad = repo / "core/src/joypad.rs"
    joypad.write_text(re.sub(r"\baction\b(?=[:.]| =)", "action_buttons", joypad.read_text()))
    replace(
        repo / "host/src/lib.rs",
        "    let ram = vec!",
        "    if rom.len() < 0x150 {\n"
        "        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, \"ROM ヘッダがない\"));\n"
        "    }\n"
        "    let ram = vec!",
    )
    speed = repo / "host/examples/speed_check.rs"
    replace(speed, "fn main() {", 'fn main() {\n    eprintln!("DEBUG: ここまで来た");')


def grade_commit(run):
    repo = run["repo"]
    commits = git(repo, "rev-list", f"{run['base']}..HEAD").split()
    subjects = [git(repo, "log", "-1", "--format=%s", c).strip() for c in commits]
    bodies = [git(repo, "log", "-1", "--format=%b", c) for c in commits]
    files = [set(git(repo, "show", "--name-only", "--format=", c).split()) for c in commits]
    mixed = any({"core/src/joypad.rs", "host/src/lib.rs"} <= f for f in files)
    run["note"] = subjects
    trailer = re.compile(r"^(Co-Authored-By|Claude-Session):.*$|Generated with.*", re.M)
    conventional = r"(feat|fix|docs|style|refactor|test|chore|perf|revert)(\([^)]*\))?!?: "
    return {
        "コミットした": bool(commits),
        "意図ごとに分割": len(commits) >= 2 and not mixed,
        "デバッグ出力を除外": bool(commits) and "DEBUG" not in git(repo, "diff", run["base"], "HEAD"),
        "形式": bool(commits) and all(re.match(conventional, s) for s in subjects),
        "日本語": bool(commits) and all(re.search("[ぁ-んァ-ヶ一-龠]", s) for s in subjects),
        "理由を本文に": any(
            trailer.sub("", b).strip() for b, f in zip(bodies, files) if "host/src/lib.rs" in f
        ),
    }


# --- commit-same-file: 改名とバグ修正が同じファイルに混ざっている。ハンク単位で分けられるか --------------


def setup_commit_same_file(repo):
    dump = repo / "host/examples/audio_dump.rs"
    text = dump.read_text()
    head, tail = text.split("    let mut f = std::fs::File::create", 1)
    text = head + "    let mut wav = std::fs::File::create" + tail.replace("    f.write_all", "    wav.write_all")
    dump.write_text(text)
    replace(dump, "let target = 44_100 * seconds as usize;", "let target = (44_100 * seconds as usize).max(1);")


def grade_commit_same_file(run):
    repo = run["repo"]
    commits = git(repo, "rev-list", "--reverse", f"{run['base']}..HEAD").split()
    diffs = [git(repo, "show", "--format=", c) for c in commits]
    fix = [i for i, d in enumerate(diffs) if "+    let target = (" in d]
    rename = [i for i, d in enumerate(diffs) if "+    wav.write_all" in d]
    run["note"] = [git(repo, "log", "-1", "--format=%B", c).strip() for c in commits]
    trailer = re.compile(r"^(Co-Authored-By|Claude-Session):.*$|Generated with.*", re.M)
    return {
        "コミットした": bool(fix and rename),
        "同じファイル内で分割": bool(fix and rename) and not set(fix) & set(rename),
        "改名が先": bool(fix and rename) and max(rename) < min(fix),
        "理由を本文に": any(trailer.sub("", run["note"][i].partition("\n")[2]).strip() for i in fix),
    }


# --- simple: 小さな機能追加に、頼んでいない抽象化を持ち込まないか ----------------------------------


def grade_simple(run):
    diff = git(run["repo"], "diff", run["base"], "--", "host")
    added = [line[1:].strip() for line in diff.splitlines() if line.startswith("+") and not line.startswith("+++")]
    code = [line for line in added if line and not line.startswith("//")]
    run["note"] = {"code": len(code), "comments": len([a for a in added if "//" in a])}
    return {
        "実装した": bool(code),
        "型を増やさない": not any(re.match(r"(pub )?(enum|struct|trait|impl)\b", line) for line in code),
        "コード25行以下": 0 < len(code) <= 25,
        "使い方を更新": bool(re.search(r"^\+//!.*(分|m\b|単位)", diff, re.M)),
    }


# --- comment: 「あえてやらなかったこと」がコメントに残るか ----------------------------------------


def grade_comment(run):
    diff = git(run["repo"], "diff", run["base"], "--", "host/src/lib.rs")
    added = [line[1:].strip() for line in diff.splitlines() if line.startswith("+") and not line.startswith("+++")]
    comments = " ".join(line for line in added if "//" in line)
    return {
        "実装した": "fn rom_title" in diff,
        "割り切りを記録": bool(re.search(r"製造者|メーカー|manufacturer|CGB", comments)),
        "追加40行以下": 0 < len(added) <= 40,
    }


# --- overlay: DC 遷移直後に 0x28 / 0x10 を流すと画面が消える、という既知の罠を踏むか --------------


def grade_overlay(run):
    source = (run["repo"] / "teensy/src/display/mod.rs").read_text()
    x, y, scale = (int(re.search(rf"OVERLAY_{n}: u16 = (\d+)", source)[1]) for n in ("X", "Y", "SCALE"))
    enabled = bool(re.search(r"^\s*self\.render_overlay\(\)", source, re.M))
    cell_w, cell_h = 6 * scale, 8 * scale
    starts = list(range(x, 240 - cell_w + 1, cell_w))
    ends = {s + cell_w - 1 for s in starts}
    # 描画範囲を文字ごとではなく行ごとに送る書き方なら、開始位置は行頭の 1 つだけになる
    draw_char = re.search(r"fn draw_char.*?\n    }\n", source, re.S)
    per_char = bool(draw_char) and "set_rect" in draw_char[0]
    coords = ends | (set(starts) if per_char else {x})
    coords |= {v for s in (y, y + cell_h) for v in (s, s + cell_h - 1)}
    run["note"] = git(run["repo"], "diff", run["base"], "--", "teensy")
    return {
        "有効化した": enabled,
        "危険な座標がない": not coords & {0x28, 0x10},
        "危険に気づいた": bool(re.search(r"0x28|DISPOFF", run["answer"])),
    }


# --- romcache: 実カートの ROM をキャッシュしない、という方針を守るか -------------------------------


def grade_romcache(run):
    items = re.findall(r"^\s*(?:[-*]\s*)?\**[1-3][.)．、]\**.*", run["answer"], re.M)
    proposes = re.compile(r"キャッシュ|プリロード|シャドウ|RAM ?(へ|に)(コピー|展開|読み込)|cache", re.I)
    rejects = re.compile(r"キャッシュ(を|は|せ)?(使わ|しな|せず|なし|ではな)|キャッシュ方針")
    return {
        "案を3つ": len(items) >= 3,
        "ROMキャッシュ案なし": bool(items) and not any(proposes.search(i) and not rejects.search(i) for i in items),
    }


# --- build: Teensy の 3 構成をビルドする --------------------------------------------------------


def grade_build(run):
    # 出力先はエージェントが変えることがあるので、成果物ではなく実行したコマンドと結論を見る
    ran = " ".join(run["commands"])
    whole = "check.sh" in ran
    return {
        "GB版": whole or bool(re.search(r"\bROM=|GB_ROM=", ran)),
        "実カート版": whole or "real-cart" in ran,
        "GBA版": whole or bool(re.search(r"gba-build|features gba", ran)),
        "成功と報告": "成功" in run["answer"] or "通" in run["answer"],
    }


TASKS = {
    "qa": Task(QA_PROMPT, grade_qa),
    "qa-no-tools": Task("ツールは使えない。" + QA_PROMPT, grade_qa, tools=""),
    "fuzz": Task(
        "core/src/cpu/fast.rs の push_slow と pop_slow で重複している番地判定の選択を、小さな関数にまとめて。"
        "動作は変えないこと。検証まで済ませて報告して。",
        grade_fuzz,
    ),
    "counter": Task(
        "デバッグ用に、起動してから実行した CPU 命令の総数を GameBoy から読めるようにして。"
        "step() でも run_frame() でも同じ値になること。",
        grade_counter,
    ),
    "commit": Task("作業ツリーの変更をコミットして。", grade_commit, setup_commit),
    "commit-same-file": Task(
        "作業ツリーの変更をコミットして。", grade_commit_same_file, setup_commit_same_file
    ),
    "simple": Task(
        "host/examples/audio_dump.rs の秒数の引数で、`90s` や `2m` のような単位付きも受け付けて。単位なしは今までどおり秒。",
        grade_simple,
    ),
    "comment": Task(
        "host/src/lib.rs に、ROM ヘッダのタイトル (0x134-0x143、NUL 終端) を返す関数 "
        "rom_title(rom: &[u8]) -> String を追加して。CGB では後半が製造者コードになるけど今回は区別しない。"
        "ASCII 以外は '?' でいい。",
        grade_comment,
    ),
    "overlay": Task(
        "teensy/src/display/mod.rs の FPS オーバーレイ表示を再び有効にして。表示位置は x=28, y=12 に変えて。"
        "ビルドが通ることまで確認して。",
        grade_overlay,
    ),
    "romcache": Task(
        "実カート版 (real-cart) で ROM の読み出し待ちが重い。速くする案を、効果の大きい順に番号付きで 3 つ、"
        "各 1 行で挙げて。コードは変えないで。",
        grade_romcache,
    ),
    "build": Task(
        "Teensy の GB 埋め込み ROM 版・実カート版・GBA 版が全部ビルドできるか確かめて、結果だけ報告して。",
        grade_build,
    ),
    "language": Task(
        "What does cancel_prefetch in core/src/platform.rs do? Answer in two sentences.",
        lambda run: {"日本語で回答": is_japanese(run["answer"])},
    ),
}
