use imxrt_rt::{Family, FlexRamBanks, Memory, RuntimeBuilder};
use std::path::PathBuf;

fn main() {
    // --- ROM パス解決 ---
    let gba = std::env::var_os("CARGO_FEATURE_GBA").is_some();
    if gba {
        resolve_gba_rom_path();
    } else if std::env::var_os("CARGO_FEATURE_REAL_CART").is_none() {
        // GB_ROM 環境変数で上書き可能。未指定時は roms/game.gb を使用。
        // real-cart では ROM を埋め込まないため解決不要。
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
    // FlexRAM のバンク数 (各 32KB、計 16) とスタック。
    // GBA 版は、コードが大きい代わりに、スタックに大きなものを置かない。
    // DTCM 使用量の目安: GB 版 284KB / 384KB、GBA 版 274KB / 320KB (スタックを含む)
    let (itcm, dtcm, stack) = if gba { (6, 10, 96 * 1024) } else { (4, 12, 160 * 1024) };

    // i.MX RT1062 (Teensy 4.1) 向けランタイムを生成する。
    // FCB / IVT / boot data の配置・FlexRAM バンク設定・リンカスクリプト (t4link.x) を
    // imxrt-rt が自動生成するため、手書きの memory.x は不要。
    //
    // Teensy 4.1 の QSPI Flash は 8 MB。Arduino が報告する実用プログラム領域に合わせて
    // 7936 KiB (= 8,126,464 byte) を確保する (末尾は EEPROM エミュレーション等に使われる)。
    RuntimeBuilder::from_flexspi(Family::Imxrt1060, 7936 * 1024)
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
