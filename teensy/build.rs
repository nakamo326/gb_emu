use imxrt_rt::{Family, FlexRamBanks, Memory, RuntimeBuilder};
use std::path::PathBuf;

fn main() {
    // --- ROM パス解決 ---
    let gba = std::env::var_os("CARGO_FEATURE_GBA").is_some();
    if gba {
        resolve_gba_rom_path();
    } else if std::env::var_os("CARGO_FEATURE_EMBED_ROM").is_some() {
        resolve_rom_path();
    }
    build_runtime(gba);
}

fn resolve_gba_rom_path() {
    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let rom_path = match std::env::var("GBA_ROM") {
        Ok(p) if !p.is_empty() => {
            let p = PathBuf::from(&p);
            if p.is_absolute() { p } else { manifest_dir.join(p) }
        }
        _ => manifest_dir.join("../gba/testdata/jsmolka/ppu_shades.gba"),
    };
    let rom_path = rom_path.canonicalize().unwrap_or_else(|e| {
        panic!("GBA ROM not found at {}: {}", rom_path.display(), e)
    });
    println!("cargo:rustc-env=GBA_ROM_PATH={}", rom_path.display());
    println!("cargo:rerun-if-env-changed=GBA_ROM");
    println!("cargo:rerun-if-changed={}", rom_path.display());
}

fn resolve_rom_path() {
    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let rom_path = match std::env::var("GB_ROM") {
        Ok(p) => {
            let p = PathBuf::from(&p);
            if p.is_absolute() { p } else { manifest_dir.join(p) }
        }
        Err(_) => manifest_dir.join("../roms/game.gb"),
    };
    let rom_path = rom_path.canonicalize().unwrap_or_else(|e| {
        panic!("ROM not found at {}: {}", rom_path.display(), e)
    });
    // cargo:rustc-env で main.rs の env!("GB_ROM_PATH") に渡す
    println!("cargo:rustc-env=GB_ROM_PATH={}", rom_path.display());
    println!("cargo:rerun-if-env-changed=GB_ROM");
    println!("cargo:rerun-if-changed={}", rom_path.display());
}

fn build_runtime(gba: bool) {
    let embeds_rom = gba || std::env::var_os("CARGO_FEATURE_EMBED_ROM").is_some();
    let uses_sd = !embeds_rom && std::env::var_os("CARGO_FEATURE_REAL_CART").is_none();

    // FlexRAM のバンク数 (各 32KB、計 16) とスタック。
    // GBA 版は、コードが大きい代わりに、スタックに大きなものを置かない。
    // GB の SD カード版は、FAT と選択画面の分だけコードが増える。内蔵 Flash の書き換え中にも動く必要があるので、
    // コードを Flash に残すことはできない。
    // DTCM 使用量の目安 (スタックを含む): GB 版 284KB、GBA 版 262KB
    let (itcm, dtcm, stack) = match (gba, uses_sd) {
        (true, _) => (6, 10, 96 * 1024),
        (false, true) => (6, 10, 160 * 1024),
        (false, false) => (4, 12, 160 * 1024),
    };

    // i.MX RT1062 (Teensy 4.1) 向けランタイムを生成する。
    // FCB / IVT / boot data の配置・FlexRAM バンク設定・リンカスクリプト (t4link.x) を
    // imxrt-rt が自動生成するため、手書きの memory.x は不要。
    //
    // Teensy 4.1 の QSPI Flash は 8 MB。Arduino が報告する実用プログラム領域に合わせて
    // 7936 KiB (= 8,126,464 byte) を確保する (末尾は EEPROM エミュレーション等に使われる)。
    //
    // ROM を埋め込まない構成では、448 KiB から後ろを SD カードの ROM の置き場所に使う (src/rom_flash.rs)。
    // プログラムがそこまで伸びたら、リンクで失敗させる。
    let flash_size = if embeds_rom { 7936 * 1024 } else { 448 * 1024 };
    RuntimeBuilder::from_flexspi(Family::Imxrt1060, flash_size)
        // FlexRAM 512 KB = 16 バンク(各32KB)を ITCM/DTCM に配分 (OCRAM は専用 OCRAM2 を使用)
        // CGB 対応で GameBoy 構造体が増大 (PPU VRAM 16KB + buffer 46KB + WRAM 32KB = ~95KB;
        // bg_pixel_buffer はスキャンライン化により 23KB → 160B へ削減済み) したため、
        // GB 版は ITCM を 128KB、DTCM を 384KB に配分している。
        // CART_RAM (32KB) は OCRAM (.uninit セクション) に移動済みのため DTCM には不要。
        .flexram_banks(FlexRamBanks {
            ocram: 0,
            itcm, // コード(.text)
            dtcm, // ベクタ・スタック・静的変数・フレームバッファ・LUT(.rodata)
        })
        .stack(Memory::Dtcm)
        // GameBoy::init_in_place により初期化時の 97KB 一時コピーを排除済み。
        // GameBoy 本体 (~97KB) + 呼び出しフレーム・割り込み余裕 (~63KB) として、GB 版は 160KB を確保する。
        .stack_size(stack)
        .stack_size_env_override("TEENSY4_STACK_SIZE")
        .vectors(Memory::Dtcm)
        .text(Memory::Itcm)
        // 命令表などの定数は毎命令読むので、待ちがなく、ROM や EWRAM と D-cache を奪い合わない DTCM に置く。
        // 数 MB ある埋め込み ROM だけは `embed_rom!` で `.xip` に置き、Flash から直接読む。
        // GB の SD カード版は、ROM を Flash へ書いている間 Flash を読めないので、`.xip` に何も置いてはいけない。
        .rodata(Memory::Dtcm)
        .data(Memory::Dtcm)
        .bss(Memory::Dtcm)
        .uninit(Memory::Ocram)
        // teensy4-bsp の rt フィーチャも "t4link.x" を生成するため、別名にして
        // リンク検索順に依存せず確実に本スクリプトが選ばれるようにする。
        .linker_script_name("gb-teensy-link.x")
        .build()
        .unwrap();
}
