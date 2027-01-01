#!/bin/bash
# リポジトリの全チェック。CI も同じものを実行する。
#
#   tools/check.sh              # すべて並列に実行する（ビルド済みなら 1 分ほど）
#   tools/check.sh test bench   # 一部だけ
#
# 必要なもの: rustup、python3、bench に qemu-system-arm、conformance に curl と git
set -uo pipefail
cd "$(dirname "$0")/.."

# 文書の参照先、ピン割り当て、検証 ROM の内容
check_repo() {
    python3 -B -m unittest discover -s tools &&
    python3 -B -m unittest discover -s pcb || return 1
    local sums
    for sums in core/testdata/*/SHA256SUMS gba/testdata/*/SHA256SUMS; do
        (cd "$(dirname "$sums")" && sha256sum --quiet -c SHA256SUMS) || return 1
    done
}

# master にないコミットの件名が、Conventional Commits の形で日本語か
check_commits() {
    local base ok=0 subject
    base=$(git merge-base HEAD origin/master 2>/dev/null || git merge-base HEAD master) || return 1
    while IFS= read -r subject; do
        [[ $subject =~ ^(feat|fix|docs|style|refactor|test|chore|perf|ci|revert)(\([^\)]+\))?!?:\  ]] &&
        python3 -c 'import re, sys; sys.exit(not re.search("[ぁ-んァ-ヶ一-龠]", sys.argv[1]))' "$subject" ||
        { echo "件名を <type>(<scope>): <日本語> の形にする: $subject"; ok=1; }
    done < <(git log --no-merges --format=%s "$base..HEAD")
    return $ok
}

check_test() {
    cargo test --workspace --release &&
    cargo test -p gb-core --release --features rgb565-output &&
    # Teensy が使う構成。確保なしのテストは、既定の feature では丸ごと消える
    cargo test -p gba-core --release --lib --features rgb565-output &&
    cargo test -p gba-core --release --lib --features scanline-only &&
    cargo test -p gba-core --release --lib --no-default-features
}

# 公開している検証 ROM の合否の表が、今の結果と一致すること。初回は ROM を取得する
check_conformance() {
    tools/conformance.sh
}

# どの構成も警告以外で落ちないこと。実機でしか分からないことは確かめられない
check_teensy() {
    make -C teensy build && tools/check_no_xip.py teensy/target/thumbv7em-none-eabihf/release/gb-teensy &&
    make -C teensy ROM="$PWD/core/testdata/acid2/cgb-acid2.gbc" build &&
    make -C teensy FEATURES=real-cart build &&
    make -C teensy gba-build
}

# 命令数と、映像・音声が変わっていないこと
check_bench() {
    command -v qemu-system-arm >/dev/null || { echo "qemu-system-arm がない (apt install qemu-system-arm)"; return 1; }
    (cd tools/m7_bench && cargo run --release) &&
    (cd tools/gba_m7_bench && cargo run --release)
}

names=("$@")
[ $# -gt 0 ] || names=(repo commits test conformance teensy bench)
for name in "${names[@]}"; do
    declare -F "check_$name" >/dev/null || { echo "不明なチェック: $name"; exit 2; }
done

# 足りないターゲットを各チェックに任せると、並列に走る rustup が同じツールチェインを書き換えて壊す
case " ${names[*]} " in
    *" teensy "* | *" bench "*) rustup target add thumbv7em-none-eabihf || exit 1 ;;
esac

logs=$(mktemp -d)
trap 'rm -rf "$logs"' EXIT
pids=()
for name in "${names[@]}"; do
    "check_$name" >"$logs/$name" 2>&1 &
    pids+=($!)
done

failed=0
for i in "${!names[@]}"; do
    if wait "${pids[$i]}"; then
        echo "ok   ${names[$i]}"
    else
        failed=1
        echo "FAIL ${names[$i]}"
        # 警告が多く、失敗の理由が埋もれるので末尾だけ見せる
        tail -n 60 "$logs/${names[$i]}" | sed 's/^/     /'
    fi
done
grep -h "insns" "$logs/bench" 2>/dev/null
exit $failed
