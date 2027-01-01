#!/bin/bash
# mGBA の検証 ROM (suite.gba) をビルドし直す。普段は使わない。
#
#   gba/testdata/mgba-suite/build.sh    # suite.gba を書き換える
#
# 配布元はビルド済みの ROM を置いていない。devkitARM の代わりに Ubuntu 24.04 のコンパイラを使う:
#   apt install gcc-arm-none-eabi libnewlib-arm-none-eabi g++ make autoconf automake libtool pkg-config libfreeimage-dev
# 同じ版なら同じ内容になる。違う版では命令の並びが変わり、時間を測る試験の結果も変わることがある。
set -euo pipefail
cd "$(dirname "$0")"
here=$PWD
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

fetch() { # <owner/repo> <commit>
    local dir=$work/${1#*/}
    git init -q "$dir"
    git -C "$dir" fetch -q --depth 1 "https://github.com/$1" "$2"
    git -C "$dir" checkout -q FETCH_HEAD
}
fetch mgba-emu/suite e6942030d25ffe3ba76c72b73a86da073ec857cc
fetch devkitPro/libgba f0e44ce9ed57e1d21f148443223408fddeacfb9d
fetch devkitPro/devkitarm-rules 51d6f3a928e1c6486afaea114e28093c025feeeb
fetch devkitPro/devkitarm-crtls 1c0c10257c44bbb5a433453bb6bba91582825492
fetch devkitPro/grit 5209ac206360dacf2a2e64d5a6a60ea3a38f512e
fetch devkitPro/gba-tools 054d507f90d32784274b6cf7e03f1c43d02d7a57
fetch devkitPro/general-tools 46086605cdc63fb02ba0ed08cdc00801ba00c6f0

export DEVKITPRO=$work/devkitpro DEVKITARM=$work/devkitpro/devkitARM PATH=$work/bin:$PATH
mkdir -p "$DEVKITARM" "$DEVKITPRO/libgba" "$work/bin"
cp "$work"/devkitarm-rules/{base_rules,base_tools,gba_rules} "$DEVKITARM/"

# 画像の変換とヘッダの書き込みに使うツール
(cd "$work/grit" && ./autogen.sh && ./configure && make -j"$(nproc)" && cp grit "$work/bin/")
gcc -O1 -w -o "$work/bin/gbafix" "$work/gba-tools/src/gbafix.c"
gcc -O1 -w -DPACKAGE_STRING='"bin2s"' -o "$work/bin/bin2s" "$work/general-tools/bin2s.c"

# 画面や SD カードへの出力は、devkitARM の newlib にしかない機能を使ううえ、suite では要らない
cd "$work/libgba"
rm -rf src/disc_io src/BoyScout src/{console,mbv2,mbv2print,mappy_print,xcomms,xcomms_print}.c
make
cp -r include lib "$DEVKITPRO/libgba/"

cd "$work/suite"
mkdir -p build include/sys
cp "$here/iosupport.h" include/sys/
# 元は mGBA 以外でも 0x04FFF600 にログを書く。mGBA が答えたときだけ書くようにする
sed -i 's/^\tlevel &= 0x7;$/\tif (*REG_DEBUG_ENABLE != 0x1DEA) return;\n&/' src/mgba.c
grep -q '!= 0x1DEA' src/mgba.c
# Ubuntu の newlib にないファイルの指定を除き、libgba の IWRAM_DATA の置き場所を足す
grep -v sync-none "$work/devkitarm-crtls/gba.specs" >build/gba.specs
sed 's/\*(\.iwram)$/*(.iwram .iwram_data)/' "$work/devkitarm-crtls/gba_cart.ld" >build/gba_cart.ld
arm-none-eabi-gcc -x assembler-with-cpp -mthumb -mthumb-interwork -march=armv4t \
    -c "$work/devkitarm-crtls/gba_crt0.s" -o build/gba_crt0.o
make LIBS='-lgba -specs=nosys.specs -Wl,--defsym=end=__end__,--defsym=fake_heap_end=0x0203fffc'

install -m 644 suite.gba "$here/suite.gba"
cd "$here"
sha256sum suite.gba >SHA256SUMS
