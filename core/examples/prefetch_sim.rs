//! Teensy 4.1 (`GpioCart`) の 1 バイト先行アドレス発行（パイプライン）の効果シミュレータ。
//!
//! 使い方:
//!   cargo run -p gb-core --release --features rgb565-output --example prefetch_sim
//!
//! 複数の代表的な GB / CGB ワークロードを `GameBoy::run_frame` で実行し、
//! 実カートリッジへの ROM リード回数・プリフェッチ HIT/MISS 率・キャンセル回数と、
//! Teensy 4.1 (Cortex-M7 @ 600MHz) の実測タイミング定数に基づく
//! 1 フレームあたりの実カート待機時間 [ms] の削減見込みを算出する。

use core::cell::Cell;
use gb_core::bootrom::Bootrom;
use gb_core::gameboy::GameBoy;
use gb_core::input::NullInput;
use gb_core::mmu::Mmu;
use gb_core::platform::{CartridgeBus, NullAudio, NullDisplay};

/// Teensy 4.1 (600 MHz) の実機バス定数（`teensy/src/cartridge.rs` と完全一致）。
const TEENSY_HZ: f64 = 600_000_000.0;
/// パイプライン無し `read_rom` の 1 リードあたり総 CPU ストール [cycles]
/// (setup 10 + access 104 + GPIO/呼出 ~25 = 139 cyc ≈ 231.7 ns)。
const BASELINE_CYCLES_PER_READ: u64 = 139;
/// パイプライン HIT 時に必要な最小経過サイクル（`ROM_ACCESS_CYCLES`）。
const PIPELINE_ACCESS_CYCLES: u64 = 112;
/// パイプライン HIT 時の固定オーバーヘッド（呼出/判定/サンプル/`/RD=H`/次アドレス発行+setup10+`/RD=L`+dsb）。
const PIPELINE_HIT_FIXED: u64 = 34;
/// パイプライン MISS 時の総コスト（旧`/RD=H` + 通常読出 139 + 次アドレス発行 24）。
const PIPELINE_MISS_CYCLES: u64 = 164;
/// `cancel_prefetch` 解除時のコスト（`/RD=H` 1発）。
const PIPELINE_CANCEL_CYCLES: u64 = 4;

struct SimCart {
    rom: Vec<u8>,
    ram: Vec<u8>,
    bank: u8,
    prefetch_addr: Cell<Option<u16>>,
    hits: Cell<u64>,
    misses: Cell<u64>,
    cancels: Cell<u64>,
    /// 直前のリードから同じ 16bit 即値連続（`addr == prev + 1` が 2 回以上続くなど）の分類用
    prev_was_hit: Cell<bool>,
    hit_runs: Cell<u64>,
}

impl SimCart {
    fn new(rom: Vec<u8>) -> Self {
        Self {
            rom,
            ram: vec![0; 0x2000],
            bank: 1,
            prefetch_addr: Cell::new(None),
            hits: Cell::new(0),
            misses: Cell::new(0),
            cancels: Cell::new(0),
            prev_was_hit: Cell::new(false),
            hit_runs: Cell::new(0),
        }
    }

    fn reset_stats(&self) {
        self.hits.set(0);
        self.misses.set(0);
        self.cancels.set(0);
        self.hit_runs.set(0);
        self.prev_was_hit.set(false);
    }

    #[inline(always)]
    fn raw_rom(&self, addr: u16) -> u8 {
        if addr < 0x4000 {
            self.rom[addr as usize % self.rom.len()]
        } else {
            let off = (self.bank as usize) * 0x4000 + (addr as usize - 0x4000);
            self.rom[off % self.rom.len()]
        }
    }
}

impl CartridgeBus for SimCart {
    #[inline(always)]
    fn read_rom(&self, addr: u16) -> u8 {
        if self.prefetch_addr.get() == Some(addr) {
            self.hits.set(self.hits.get() + 1);
            if self.prev_was_hit.get() {
                self.hit_runs.set(self.hit_runs.get() + 1);
            }
            self.prev_was_hit.set(true);
        } else {
            self.misses.set(self.misses.get() + 1);
            self.prev_was_hit.set(false);
        }
        let next = addr.wrapping_add(1);
        if next < 0x8000 {
            self.prefetch_addr.set(Some(next));
        } else {
            self.prefetch_addr.set(None);
        }
        self.raw_rom(addr)
    }

    #[inline(always)]
    fn read(&self, addr: u16) -> u8 {
        if addr < 0x8000 {
            return self.read_rom(addr);
        }
        self.prefetch_addr.set(None);
        self.prev_was_hit.set(false);
        if (0xA000..=0xBFFF).contains(&addr) {
            self.ram[(addr - 0xA000) as usize]
        } else {
            0xFF
        }
    }

    #[inline(always)]
    fn cancel_prefetch(&self) {
        if self.prefetch_addr.get().is_some() {
            self.cancels.set(self.cancels.get() + 1);
            self.prefetch_addr.set(None);
            self.prev_was_hit.set(false);
        }
    }

    fn write(&mut self, addr: u16, val: u8) {
        self.cancel_prefetch();
        if (0x2000..=0x3FFF).contains(&addr) {
            let b = val & 0x1F;
            self.bank = if b == 0 { 1 } else { b };
        } else if (0xA000..=0xBFFF).contains(&addr) {
            self.ram[(addr - 0xA000) as usize] = val;
        }
    }
}

fn emit(rom: &mut [u8], p: &mut usize, bytes: &[u8]) {
    rom[*p..*p + bytes.len()].copy_from_slice(bytes);
    *p += bytes.len();
}

/// ワークロード 1: DMG 標準（VBlank/Timer 割込 + ポーリング + HALT）
fn rom_dmg_standard() -> Vec<u8> {
    let mut rom = vec![0x00u8; 0x8000];
    rom[0x0040..0x0048].copy_from_slice(&[0xF5, 0xF0, 0x80, 0x3C, 0xE0, 0x80, 0xF1, 0xD9]);
    rom[0x0050..0x0058].copy_from_slice(&[0xF5, 0xF0, 0x81, 0x3C, 0xE0, 0x81, 0xF1, 0xD9]);
    rom[0x0100..0x0103].copy_from_slice(&[0xC3, 0x50, 0x01]);
    let mut p = 0x0150;
    emit(&mut rom, &mut p, &[0x31, 0x00, 0xD0]); // LD SP, $D000
    emit(&mut rom, &mut p, &[0x3E, 0x80, 0xE0, 0x06, 0x3E, 0x05, 0xE0, 0x07]);
    emit(&mut rom, &mut p, &[0x3E, 0x05, 0xE0, 0xFF, 0xFB]);
    emit(&mut rom, &mut p, &[0x3E, 0x93, 0xE0, 0x40]);

    let main_loop = p;
    // 毎フレーム WRAM エンティティ更新 (32 体分の座標・速度・状態更新を模擬)
    emit(&mut rom, &mut p, &[0x21, 0x00, 0xC1, 0x06, 0x20]); // LD HL,$C100; LD B,32
    let ent_loop = p;
    emit(&mut rom, &mut p, &[0x7E, 0x3C, 0x22, 0x7E, 0x80, 0x22, 0x05]); // 座標+速度更新
    let rel = (ent_loop as isize - (p as isize + 2)) as u8;
    emit(&mut rom, &mut p, &[0x20, rel]);
    // HBlank / VBlank 待ち + HALT
    let wait_vb = p;
    emit(&mut rom, &mut p, &[0xF0, 0x44, 0xFE, 0x90]);
    let rel = (wait_vb as isize - (p as isize + 2)) as u8;
    emit(&mut rom, &mut p, &[0x38, rel]);
    emit(&mut rom, &mut p, &[0x76]); // HALT
    emit(&mut rom, &mut p, &[0xC3, (main_loop & 0xFF) as u8, (main_loop >> 8) as u8]);
    rom
}

/// ワークロード 2: CGB 倍速・アクションゲーム模擬（CALL/RET 多用・ALU 計算・分岐・OAM/WRAM 更新）
fn rom_cgb_action_heavy() -> Vec<u8> {
    let mut rom = vec![0x00u8; 0x1_0000];
    rom[0x0143] = 0x80; // CGB
    rom[0x0040..0x0048].copy_from_slice(&[0xF5, 0xF0, 0x80, 0x3C, 0xE0, 0x80, 0xF1, 0xD9]);
    rom[0x0100..0x0103].copy_from_slice(&[0xC3, 0x50, 0x01]);

    // 0x0300: サブルーチン（物理・衝突計算を模擬する長めの直線コード + RET）
    let mut s = 0x0300;
    emit(&mut rom, &mut s, &[0xC5, 0xD5, 0xE5]); // PUSH BC, DE, HL
    emit(&mut rom, &mut s, &[0x7E, 0xC6, 0x03, 0xE6, 0x7F, 0x22]); // LD A,(HL); ADD 3; AND $7F; LD (HL+),A
    emit(&mut rom, &mut s, &[0x7E, 0x80, 0xCB, 0x37, 0xAD, 0x22]); // SWAP A; XOR L; LD (HL+),A
    emit(&mut rom, &mut s, &[0x7E, 0xD6, 0x01, 0x22]);             // SUB 1; LD (HL+),A
    emit(&mut rom, &mut s, &[0x7E, 0xCB, 0x47, 0x28, 0x02, 0x3C, 0x3C, 0x22]); // BIT 0,A; JR Z,+2; INC A; INC A
    emit(&mut rom, &mut s, &[0xE1, 0xD1, 0xC1, 0xC9]); // POP HL, DE, BC; RET

    let mut p = 0x0150;
    emit(&mut rom, &mut p, &[0x31, 0x00, 0xD0]);
    emit(&mut rom, &mut p, &[0x3E, 0x01, 0xE0, 0x4D, 0x10, 0x00]); // CGB 2x
    emit(&mut rom, &mut p, &[0x3E, 0x01, 0xE0, 0xFF, 0xFB]);
    emit(&mut rom, &mut p, &[0x3E, 0x93, 0xE0, 0x40]);

    let main_loop = p;
    // 1 フレーム内で 120 回サブルーチンを呼び出し（CGB 倍速 CPU をほぼ使い切る実ゲーム負荷）
    emit(&mut rom, &mut p, &[0x21, 0x00, 0xC2, 0x06, 0x78]); // LD HL,$C200; LD B,120
    let body = p;
    emit(&mut rom, &mut p, &[0xCD, 0x00, 0x03]); // CALL $0300
    emit(&mut rom, &mut p, &[0x23, 0x23, 0x23, 0x23, 0x05]); // HL+=4; DEC B
    let rel = (body as isize - (p as isize + 2)) as u8;
    emit(&mut rom, &mut p, &[0x20, rel]);
    // バンク切替 + ROM テーブル参照 16 バイト + VBlank 待ち
    emit(&mut rom, &mut p, &[0x3E, 0x02, 0xEA, 0x00, 0x20]);
    emit(&mut rom, &mut p, &[0x21, 0x00, 0x40, 0x11, 0x00, 0xC6, 0x06, 0x10]);
    let copy_l = p;
    emit(&mut rom, &mut p, &[0x2A, 0x12, 0x13, 0x05]); // LD A,(HL+); LD (DE),A; INC DE; DEC B
    let rel = (copy_l as isize - (p as isize + 2)) as u8;
    emit(&mut rom, &mut p, &[0x20, rel]);
    emit(&mut rom, &mut p, &[0x76]); // HALT
    emit(&mut rom, &mut p, &[0xC3, (main_loop & 0xFF) as u8, (main_loop >> 8) as u8]);
    rom
}

/// ワークロード 3: CGB 倍速 + HDMA (ROM→VRAM 毎フレーム 2KB 連続転送) + 計算ループ
fn rom_cgb_hdma_streaming() -> Vec<u8> {
    let mut rom = vec![0x00u8; 0x1_0000];
    rom[0x0143] = 0x80; // CGB
    rom[0x0040..0x0048].copy_from_slice(&[0xF5, 0xF0, 0x80, 0x3C, 0xE0, 0x80, 0xF1, 0xD9]);
    rom[0x0100..0x0103].copy_from_slice(&[0xC3, 0x50, 0x01]);
    let mut p = 0x0150;
    emit(&mut rom, &mut p, &[0x31, 0x00, 0xD0]);
    emit(&mut rom, &mut p, &[0x3E, 0x01, 0xE0, 0x4D, 0x10, 0x00]); // CGB 2x
    emit(&mut rom, &mut p, &[0x3E, 0x01, 0xE0, 0xFF, 0xFB]);
    emit(&mut rom, &mut p, &[0x3E, 0x93, 0xE0, 0x40]);

    let main_loop = p;
    // GDMA (汎用 DMA) で ROM $4000 → VRAM $8000 へ 2048 バイト (128 ブロック = $7F) 一括転送
    emit(&mut rom, &mut p, &[0x3E, 0x40, 0xE0, 0x51, 0x3E, 0x00, 0xE0, 0x52]); // HDMA1/2 = $4000
    emit(&mut rom, &mut p, &[0x3E, 0x80, 0xE0, 0x53, 0x3E, 0x00, 0xE0, 0x54]); // HDMA3/4 = $8000
    emit(&mut rom, &mut p, &[0x3E, 0x7F, 0xE0, 0x55]);                         // GDMA 2048B
    // 軽い WRAM ループ + HALT
    emit(&mut rom, &mut p, &[0x21, 0x00, 0xC0, 0x06, 0x40]);
    let lp = p;
    emit(&mut rom, &mut p, &[0x7E, 0x3C, 0x22, 0x05]);
    let rel = (lp as isize - (p as isize + 2)) as u8;
    emit(&mut rom, &mut p, &[0x20, rel]);
    emit(&mut rom, &mut p, &[0x76]);
    emit(&mut rom, &mut p, &[0xC3, (main_loop & 0xFF) as u8, (main_loop >> 8) as u8]);
    rom
}

/// ワークロード 4: CGB 倍速・CPU 100% 連続稼働（HALT なし、最悪負荷ゲーム模擬）
fn rom_cgb_max_cpu_no_halt() -> Vec<u8> {
    let mut rom = vec![0x00u8; 0x1_0000];
    rom[0x0143] = 0x80; // CGB
    rom[0x0040..0x0048].copy_from_slice(&[0xF5, 0xF0, 0x80, 0x3C, 0xE0, 0x80, 0xF1, 0xD9]);
    rom[0x0100..0x0103].copy_from_slice(&[0xC3, 0x50, 0x01]);

    // 0x0300: 物理・AI ルーチン（CALL/RET + ALU + WRAM 読書き + 条件分岐）
    let mut s = 0x0300;
    emit(&mut rom, &mut s, &[0xC5, 0xE5]); // PUSH BC, HL
    emit(&mut rom, &mut s, &[0x7E, 0xC6, 0x05, 0x22, 0x7E, 0x90, 0x22]);
    emit(&mut rom, &mut s, &[0xCB, 0x47, 0x28, 0x02, 0x3C, 0x2F, 0x22]);
    emit(&mut rom, &mut s, &[0xE1, 0xC1, 0xC9]); // POP HL, BC; RET

    let mut p = 0x0150;
    emit(&mut rom, &mut p, &[0x31, 0x00, 0xD0]);
    emit(&mut rom, &mut p, &[0x3E, 0x01, 0xE0, 0x4D, 0x10, 0x00]); // CGB 2x
    emit(&mut rom, &mut p, &[0x3E, 0x01, 0xE0, 0xFF, 0xFB]);
    emit(&mut rom, &mut p, &[0x3E, 0x93, 0xE0, 0x40]);

    let main_loop = p;
    // HALT なしで全 35,112 M-cycle を連続実行し続ける（最重 CGB 2x タイトル想定）
    emit(&mut rom, &mut p, &[0x21, 0x00, 0xC2, 0x06, 0x40]);
    let lp = p;
    emit(&mut rom, &mut p, &[0xCD, 0x00, 0x03, 0x05]);
    let rel = (lp as isize - (p as isize + 2)) as u8;
    emit(&mut rom, &mut p, &[0x20, rel]);
    emit(&mut rom, &mut p, &[0xC3, (main_loop & 0xFF) as u8, (main_loop >> 8) as u8]);
    rom
}

fn eval_workload(label: &str, rom: Vec<u8>, warmup_frames: usize, measure_frames: usize) {
    let mmu = Mmu::new(Bootrom::disabled(), SimCart::new(rom));
    let mut gb = GameBoy::new(mmu, NullDisplay, NullAudio, NullInput);
    for _ in 0..warmup_frames {
        gb.run_frame();
    }
    gb.mmu().cart.reset_stats();
    for _ in 0..measure_frames {
        gb.run_frame();
    }

    let hits = gb.mmu().cart.hits.get();
    let misses = gb.mmu().cart.misses.get();
    let cancels = gb.mmu().cart.cancels.get();
    let total = hits + misses;
    let reads_per_frame = total as f64 / measure_frames as f64;
    let hit_rate = if total > 0 {
        hits as f64 * 100.0 / total as f64
    } else {
        0.0
    };

    let base_cyc_per_frame = reads_per_frame * BASELINE_CYCLES_PER_READ as f64;
    let base_ms = base_cyc_per_frame / TEENSY_HZ * 1000.0;

    println!("--- {label} ---");
    println!(
        "  ROM リード/フレーム: {reads_per_frame:8.0} 回  (HIT: {hit_rate:5.1}%, MISS: {:5.1}%, cancel: {:.1}/f)",
        100.0 - hit_rate,
        cancels as f64 / measure_frames as f64
    );
    println!(
        "  従来 (非パイプライン): {base_ms:6.3} ms/f  (139 cyc/read @ 600MHz)"
    );

    // HIT 間の平均 CPU 処理時間 E (Cortex-M7 サイクル) に対する感度分析:
    // - E=40  (超軽量 1byte 命令連打 / 控えめ見積り)
    // - E=70  (通常の命令 + ALU/WRAM/HRAM 実行の標準見積り)
    // - E=112 (PPU/Timer/APU 同期・スタック・メモリアクセス込みの理想上限)
    for &(tag, avg_overlap_cyc) in &[
        ("控えめ (E=40cyc) ", 40u64),
        ("標準   (E=70cyc) ", 70u64),
        ("上限   (E>=112c) ", 112u64),
    ] {
        let rem_wait = if avg_overlap_cyc < PIPELINE_ACCESS_CYCLES {
            let r = PIPELINE_ACCESS_CYCLES - avg_overlap_cyc;
            ((r + 1) >> 1) * 2
        } else {
            0
        };
        let hit_cyc = PIPELINE_HIT_FIXED + rem_wait;
        let pipe_cyc_total =
            hits * hit_cyc + misses * PIPELINE_MISS_CYCLES + cancels * PIPELINE_CANCEL_CYCLES;
        let pipe_ms = (pipe_cyc_total as f64 / measure_frames as f64) / TEENSY_HZ * 1000.0;
        let saved_ms = base_ms - pipe_ms;
        let saved_pct = if base_ms > 0.0 {
            saved_ms * 100.0 / base_ms
        } else {
            0.0
        };
        println!(
            "  パイプライン [{tag}]: {pipe_ms:6.3} ms/f  (削減: {saved_ms:+6.3} ms/f, {saved_pct:+5.1}%)"
        );
    }
    println!();
}

fn main() {
    println!("=== Teensy 4.1 (600MHz) 1バイト先行アドレス発行 シミュレーション ===\n");
    eval_workload("1. DMG 標準 (WRAM更新 + ポーリング + HALT)", rom_dmg_standard(), 5, 60);
    eval_workload(
        "2. CGB 倍速・高負荷アクション (CALL/RET多用 + バンク切替 + テーブル参照)",
        rom_cgb_action_heavy(),
        5,
        60,
    );
    eval_workload(
        "3. CGB 倍速 + GDMA 2KB連続転送 + WRAM更新",
        rom_cgb_hdma_streaming(),
        5,
        60,
    );
    eval_workload(
        "4. CGB 倍速・CPU 100% 連続稼働 (HALTなし・最悪負荷)",
        rom_cgb_max_cpu_no_halt(),
        5,
        60,
    );
}
