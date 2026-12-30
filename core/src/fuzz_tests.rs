//! `GameBoy::step()`（1 M-cycle 厳密モデル）と `GameBoy::run_frame()`（高速パス）の差分ファジング。
//!
//! 個別シナリオのテストでは踏みきれない命令 × I/O × 境界またぎの組合せを、乱数プログラムで
//! 機械的に突き合わせる（APU 単体の同様のテストも含む）。
//! シード数は `FUZZ_SEEDS`、開始シードは `FUZZ_BASE` で変更できる。

use crate::bootrom::Bootrom;
use crate::gameboy::GameBoy;
use crate::input::{ButtonState, InputSource};
use crate::mmu::Mmu;
use crate::platform::{AudioSink, CartridgeBus, Display};

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 16) as u32
    }
    fn below(&mut self, n: u32) -> u32 {
        self.next() % n
    }
    fn byte(&mut self) -> u8 {
        self.next() as u8
    }
    fn pick<T: Copy>(&mut self, xs: &[T]) -> T {
        xs[self.below(xs.len() as u32) as usize]
    }
}

const ROM_BANKS: usize = 4;

/// バンク切替と外部 RAM を持つ最小カート。
struct BankedCart {
    rom: Vec<u8>,
    ram: Vec<u8>,
    bank: usize,
}
impl CartridgeBus for BankedCart {
    fn read(&self, addr: u16) -> u8 {
        match addr {
            0x0000..=0x3FFF => self.rom[addr as usize],
            0x4000..=0x7FFF => self.rom[self.bank * 0x4000 + (addr as usize & 0x3FFF)],
            _ => self.ram[addr as usize & 0x1FFF],
        }
    }
    fn write(&mut self, addr: u16, val: u8) {
        match addr {
            0x0000..=0x7FFF => self.bank = (val as usize % ROM_BANKS).max(1),
            _ => self.ram[addr as usize & 0x1FFF] = val,
        }
    }
}

#[derive(Default)]
struct Frames(Vec<Vec<u16>>);
impl Display for Frames {
    fn draw(&mut self, buffer: &[u16]) {
        self.0.push(buffer.to_vec());
    }
}

#[derive(Default)]
struct Samples(Vec<(f32, f32)>);
impl AudioSink for Samples {
    fn push(&mut self, l: f32, r: f32) {
        self.0.push((l, r));
    }
}

/// フレームごとに押下状態が変わる入力（Joypad 割り込みを発生させる）。
struct TogglingInput(u32);
impl InputSource for TogglingInput {
    fn poll(&mut self) -> ButtonState {
        self.0 += 1;
        let mut s = ButtonState::default();
        s.a = self.0 & 1 != 0;
        s.left = self.0 & 2 != 0;
        s
    }
}

type Gb = GameBoy<BankedCart, Frames, Samples, TogglingInput>;

fn new_gb(rom: &[u8]) -> Gb {
    let cart = BankedCart { rom: rom.to_vec(), ram: vec![0; 0x2000], bank: 1 };
    GameBoy::new(
        Mmu::new(Bootrom::disabled(), cart),
        Frames::default(),
        Samples::default(),
        TogglingInput(0),
    )
}

/// 乱数命令列を 1 命令（または意味のある数命令）ずつ生成する。
fn emit_random(rng: &mut Rng, out: &mut Vec<u8>) {
    // 周辺回路へ触れる頻度を上げるため I/O レジスタは偏らせて選ぶ
    const IO: &[u8] = &[
        0x00, 0x01, 0x02, 0x04, 0x05, 0x06, 0x07, 0x0F, 0x10, 0x11, 0x12, 0x13, 0x14, 0x16, 0x17,
        0x18, 0x19, 0x1A, 0x1B, 0x1C, 0x1D, 0x1E, 0x20, 0x21, 0x22, 0x23, 0x24, 0x25, 0x26, 0x30,
        0x37, 0x3F, 0x41, 0x42, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4A, 0x4B, 0x4D, 0x4F,
        0x51, 0x52, 0x53, 0x54, 0x55, 0x68, 0x69, 0x6A, 0x6B, 0x6C, 0x70, 0x80, 0x90, 0xFE, 0xFF,
    ];
    const HI: &[u8] = &[
        0x20, 0x41, 0x80, 0x88, 0x98, 0x9C, 0xA0, 0xC0, 0xC1, 0xD0, 0xDF, 0xE0, 0xFD, 0xFE, 0xFF,
    ];
    match rng.below(100) {
        0..=29 => {
            // レジスタ間・ALU・(HL) 系
            let op = 0x40 + rng.below(0x80) as u8;
            out.push(if op == 0x76 { 0x00 } else { op });
        }
        30..=39 => out.push(rng.pick(&[
            0x02, 0x03, 0x04, 0x05, 0x07, 0x09, 0x0A, 0x0B, 0x0C, 0x0D, 0x0F, 0x12, 0x13, 0x14,
            0x15, 0x17, 0x19, 0x1A, 0x1B, 0x1C, 0x1D, 0x1F, 0x22, 0x23, 0x24, 0x25, 0x27, 0x29,
            0x2A, 0x2B, 0x2C, 0x2D, 0x2F, 0x32, 0x33, 0x34, 0x35, 0x37, 0x39, 0x3A, 0x3B, 0x3C,
            0x3D, 0x3F, 0xE2, 0xF2, 0xF9,
        ])),
        40..=47 => {
            let op = rng.pick(&[
                0x06u8, 0x0E, 0x16, 0x1E, 0x26, 0x2E, 0x36, 0x3E, 0xC6, 0xCE, 0xD6, 0xDE, 0xE6,
                0xEE, 0xF6, 0xFE, 0xE8, 0xF8,
            ]);
            // H へは有効なメモリページを入れてアクセス先を散らす
            let v = if op == 0x26 { rng.pick(HI) } else { rng.byte() };
            out.extend([op, v]);
        }
        48..=55 => out.extend([0xCB, rng.byte()]),
        56..=61 => {
            let op = rng.pick(&[0x01u8, 0x11, 0x21]);
            let hi = rng.pick(HI);
            let lo = if hi == 0xFF { rng.pick(IO) } else { rng.byte() };
            out.extend([op, lo, hi]);
        }
        62..=73 => {
            let op = rng.pick(&[0xE0u8, 0xE0, 0xF0]);
            if rng.below(2) == 0 {
                out.extend([0x3E, rng.byte()]);
            }
            out.extend([op, rng.pick(IO)]);
        }
        74..=77 => {
            let op = rng.pick(&[0xEAu8, 0xFA, 0x08]);
            let hi = rng.pick(HI);
            let lo = if hi == 0xFF { rng.pick(IO) } else { rng.byte() };
            out.extend([op, lo, hi]);
        }
        // LCDC。OFF のままだと PPU の経路を通らなくなるため ON に偏らせる
        78..=79 => {
            let on = if rng.below(4) == 0 { 0 } else { 0x80 };
            out.extend([0x3E, rng.byte() | on, 0xE0, 0x40]);
        }
        80..=83 => out.push(rng.pick(&[0xC5, 0xD5, 0xE5, 0xF5, 0xC1, 0xD1, 0xE1, 0xF1])),
        84..=88 => out.extend([
            rng.pick(&[0x18u8, 0x20, 0x28, 0x30, 0x38]),
            rng.pick(&[0u8, 1, 2, 3, 5, 9, 0xF8, 0xF0]),
        ]),
        89..=91 => {
            let op = rng.pick(&[0xC3u8, 0xC2, 0xCA, 0xD2, 0xDA, 0xCD, 0xC4, 0xCC, 0xD4, 0xDC]);
            out.extend([op, rng.byte(), 1 + rng.below(0x7E) as u8]);
        }
        92 => out.push(rng.pick(&[0xC0, 0xC8, 0xD0, 0xD8, 0xC9, 0xD9])),
        93 => out.push(rng.pick(&[0xC7, 0xCF, 0xD7, 0xDF, 0xE7, 0xEF, 0xF7, 0xFF])),
        94 => out.push(rng.pick(&[0xF3, 0xFB, 0xFB, 0x76, 0x76])),
        // LY / STAT / HRAM / IF ポーリング（ワープ経路）
        95 => {
            let reg = rng.pick(&[0x44u8, 0x41, 0x80, 0x0F]);
            let (alu, imm) = (rng.pick(&[0xE6u8, 0xFE]), rng.pick(&[1u8, 2, 3, 0x40, 0x90]));
            out.extend([0xF0, reg, alu, imm, rng.pick(&[0x20u8, 0x28, 0x38]), 0xFA]);
        }
        // DEC r / JR NZ ディレイループ
        96 => {
            let r = rng.pick(&[0u8, 1, 2, 3, 4, 5, 7]);
            out.extend([0x06 | (r << 3), rng.byte(), 0x05 | (r << 3), 0x20, 0xFD]);
        }
        // SP を安全域へ戻す
        97..=98 => out.extend([0x31, rng.pick(&[0xF0u8, 0xFE]), rng.pick(&[0xDFu8, 0xCF, 0xFF])]),
        // 倍速切替
        _ => out.extend([0x3E, 0x01, 0xE0, 0x4D, 0x10, 0x00]),
    }
}

fn build_random_rom(rng: &mut Rng) -> Vec<u8> {
    let mut rom = Vec::with_capacity(ROM_BANKS * 0x4000);
    while rom.len() < ROM_BANKS * 0x4000 {
        emit_random(rng, &mut rom);
    }
    rom.truncate(ROM_BANKS * 0x4000);
    for v in (0x40..=0x60).step_by(8) {
        // ISR: A を退避して HRAM カウンタを進める
        rom[v..v + 8].copy_from_slice(&[0xF5, 0xF0, 0x80, 0x3C, 0xE0, 0x80, 0xF1, 0xD9]);
    }
    rom[0x100..0x103].copy_from_slice(&[0xC3, 0x50, 0x01]);
    rom[0x143] = if rng.below(4) == 0 { 0x00 } else { 0x80 };
    let mut init = vec![0x31, 0xF0, 0xDF];
    if rng.below(2) == 0 {
        init.extend([0x3E, 0x01, 0xE0, 0x4D, 0x10, 0x00]);
    }
    for (reg, val) in [
        (0x07u8, 0x04 | rng.byte()),
        (0x06, rng.byte()),
        (0x26, 0x80),
        (0x24, 0x77),
        (0x25, rng.byte()),
        (0x45, rng.byte() % 154),
        (0x41, rng.byte() & 0x78),
        (0x40, rng.byte() | 0x80),
        (0xFF, rng.byte() & 0x1F),
    ] {
        init.extend([0x3E, val, 0xE0, reg]);
    }
    init.push(0xFB);
    rom[0x150..0x150 + init.len()].copy_from_slice(&init);
    rom
}

fn assert_same_state(fast: &Gb, reference: &Gb, ctx: &str) {
    assert_eq!(fast.debug_cpu(), reference.debug_cpu(), "{ctx}: cpu");
    assert_eq!(fast.cpu_snapshot(), reference.cpu_snapshot(), "{ctx}: regs");
    let (f, r) = (fast.mmu(), reference.mmu());
    assert_eq!((f.if_, f.ie), (r.if_, r.ie), "{ctx}: IF/IE");
    for addr in (0xC000..=0xDFFFu16).chain(0xFEA0..=0xFFFE) {
        assert_eq!(f.read(addr), r.read(addr), "{ctx}: mem {addr:#06x}");
    }
    assert!(f.ppu.memory_snapshot() == r.ppu.memory_snapshot(), "{ctx}: VRAM/OAM");
    assert_eq!(f.cart.ram, r.cart.ram, "{ctx}: SRAM");
}

fn env_or(key: &str, default: u64) -> u64 {
    std::env::var(key).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}

/// 過去の不一致には 200 万番台・900 万番台のシードでようやく見つかったものがあるので、既定でも多めに回す。
/// 高速パスを大きく変えたときは FUZZ_BASE をずらして範囲をさらに広げる。最適化なしのビルドは遅いので絞る。
const RELEASE_SEEDS: u64 = 5000;
const DEBUG_SEEDS: u64 = 200;

fn default_seeds() -> u64 {
    if cfg!(debug_assertions) { DEBUG_SEEDS } else { RELEASE_SEEDS }
}

/// シードを全コアに分けて `run` に渡し、戻り値の合計を返す。
fn sum_over_seeds(seeds: &[u64], run: impl Fn(u64) -> usize + Sync) -> usize {
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
    let next = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|scope| {
        let workers: Vec<_> = (0..threads)
            .map(|_| {
                scope.spawn(|| {
                    let mut sum = 0;
                    while let Some(&seed) = seeds.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)) {
                        sum += run(seed);
                    }
                    sum
                })
            })
            .collect();
        workers
            .into_iter()
            .map(|w| w.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic)))
            .sum()
    })
}

const FRAMES: usize = 4;

/// `step()` と `run_frame()` で同じ ROM を [`FRAMES`] フレームまで実行して突き合わせ、比べたフレーム数を返す。
fn compare_frames(rom: &[u8], seed: u64) -> usize {
    let mut compared = 0;
    let mut reference = new_gb(rom);
    let mut fast = new_gb(rom);

    for frame in 0..FRAMES {
        // LCD の ON/OFF を繰り返すとフレームが完成せず run_frame() が返らないため、先に参照側で確認する
        let mut ran_io = false;
        let completed = (0..200_000).any(|_| {
            let ready = reference.step().frame_ready;
            ran_io |= (0xFF00..=0xFF80).contains(&reference.debug_cpu().0);
            ready
        });
        // I/O レジスタ自体を命令として実行した場合は比較しない。DIV や波形 RAM のように時刻で変わる値を
        // 先読みするため run_fast では一致しないが、正規のソフトでは起きず、防ぐには全ての
        // JP / RET に判定を足すことになるため、あえて対応しない。
        if !completed || ran_io {
            break;
        }
        assert!(fast.run_frame().frame_ready);
        let ctx = format!("seed={seed} frame={frame}");
        assert_same_state(&fast, &reference, &ctx);
        assert!(fast.display_mut().0 == reference.display_mut().0, "{ctx}: framebuffer");
        assert!(fast.audio_mut().0 == reference.audio_mut().0, "{ctx}: audio");
        compared += 1;
    }
    compared
}

#[test]
fn run_frame_matches_step_on_random_programs() {
    let (base, count) = (env_or("FUZZ_BASE", 1), env_or("FUZZ_SEEDS", default_seeds()));
    // 過去に不一致を検出したシードは常に実行する
    let seeds: Vec<u64> = [2305066, 2405829, 5128960, 9002197].into_iter().chain(base..base + count).collect();

    let compared = sum_over_seeds(&seeds, |seed| {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        compare_frames(&build_random_rom(&mut rng), seed)
    });
    // 大半のシードで比較が成立していること（生成器が壊れて素通りするのを防ぐ）
    assert!(compared as u64 >= count * FRAMES as u64 / 2, "only {compared} frames compared");
}

/// HBlank DMA・HALT・速度の切り替え・APU への書き込みを短い間隔で繰り返すプログラム。
/// 乱数の命令列では、これらが重なることも、割り込みなしで切り替えが終わることも少ない。
fn build_hdma_halt_rom(rng: &mut Rng) -> Vec<u8> {
    let mut rom = vec![0; ROM_BANKS * 0x4000];
    for v in (0x40..=0x60).step_by(8) {
        // ISR: HDMA5 を読んで WRAM に残す
        rom[v..v + 8].copy_from_slice(&[0xF5, 0xF0, 0x55, 0xEA, rng.byte(), 0xC1, 0xF1, 0xD9]);
    }
    rom[0x100..0x103].copy_from_slice(&[0xC3, 0x50, 0x01]);
    rom[0x143] = 0x80;
    let ldh = |reg: u8, val: u8| [0x3E, val, 0xE0, reg];
    let mut code = vec![0x31, 0xF0, 0xDF];
    for (reg, val) in [
        (0x26, 0x80),
        (0x24, 0x77),
        (0x25, 0xFF),
        (0x07, 0x04 | rng.byte()),
        (0x45, rng.byte() % 154),
        (0x41, rng.byte() & 0x78),
        (0x40, 0x91),
        (0x43, rng.byte()),
    ] {
        code.extend(ldh(reg, val));
    }
    while code.len() < 0x1000 {
        code.extend(std::iter::repeat_n(0, rng.below(40) as usize));
        match rng.below(9) {
            0..=1 => {
                let src = rng.pick(&[0xC0u8, 0x40]);
                code.extend(ldh(0x51, src));
                code.extend(ldh(0x52, rng.byte()));
                code.extend(ldh(0x55, 0x80 | rng.byte()));
            }
            // HALT から必ず復帰できるよう、VBlank か STAT を許可する
            2..=3 => {
                code.extend(ldh(0xFF, rng.pick(&[1u8, 3, 7])));
                code.extend([rng.pick(&[0xF3u8, 0xFB]), 0x00, 0x76, 0x00]);
            }
            4 => {
                code.extend(ldh(0xFF, rng.pick(&[0u8, 0, 1, 2, 4])));
                code.extend(ldh(0x4D, 0x01));
                code.extend([0x10, 0x00]);
            }
            5 => code.extend([0x3C, 0xE0, rng.pick(&[0x11u8, 0x13, 0x14, 0x23, 0x30])]),
            6 => code.extend([0xF0, rng.pick(&[0x04u8, 0x05, 0x26, 0x41, 0x44, 0x55]), 0xE0, 0x90 + rng.below(16) as u8]),
            // 要求されたブロックが送られる前に、転送先・長さ・VRAM バンクが変わるか、取り消される
            7 => {
                let (reg, val) = rng.pick(&[(0x54u8, 0xFFu8), (0x55, 0x03), (0x55, 0x83), (0x4F, 0x01)]);
                code.extend(ldh(reg, rng.byte() & val | val & 0x80));
            }
            _ => code.extend([0xAF, 0xE0, 0x0F]),
        }
    }
    code.extend([0xC3, 0x50, 0x01]);
    rom[0x150..0x150 + code.len()].copy_from_slice(&code);
    rom
}

#[test]
fn run_frame_matches_step_with_hblank_dma_halt_and_speed_switch() {
    let (base, count) = (env_or("FUZZ_BASE", 1), env_or("FUZZ_SEEDS", default_seeds() / 5));
    let seeds: Vec<u64> = (base..base + count).collect();
    let compared = sum_over_seeds(&seeds, |seed| {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        compare_frames(&build_hdma_halt_rom(&mut rng), seed)
    });
    assert_eq!(compared as u64, count * FRAMES as u64);
}

/// Window に関わるレジスタを、行のあらゆる位置で書き換えるプログラム。
/// 乱数の命令列では、WY が LY と一致することも、Window の途中で設定が変わることも少ない。
fn build_window_rom(rng: &mut Rng) -> Vec<u8> {
    let mut rom = vec![0; ROM_BANKS * 0x4000];
    for v in (0x40..=0x60).step_by(8) {
        rom[v] = 0xD9;
    }
    rom[0x100..0x103].copy_from_slice(&[0xC3, 0x50, 0x01]);
    rom[0x143] = rng.pick(&[0x00u8, 0x80]);
    let ldh = |reg: u8, val: u8| [0x3E, val, 0xE0, reg];
    let lcdc = |rng: &mut Rng| 0x81 | rng.byte() & 0x7E | rng.pick(&[0u8, 0x20, 0x20]);
    let wx = |rng: &mut Rng| if rng.below(3) == 0 { rng.byte() } else { rng.below(24) as u8 };
    let mut code = vec![0xF3, 0x31, 0xF0, 0xDF];
    // OAM DMA は、プログラムのある ROM のバスを使うので、割り込みを禁止して HRAM で待つ
    for (i, val) in [0xE0, 0x46, 0x3E, 0x28, 0x3D, 0x20, 0xFD, 0xC9].into_iter().enumerate() {
        code.extend(ldh(0xE0 + i as u8, val));
    }
    code.extend([0x3E, 0x38 | rng.byte() & 7, 0xCD, 0xE0, 0xFF]);
    for (reg, val) in [
        (0x47, 0xE4),
        (0x45, rng.byte() % 154),
        (0x41, rng.byte() & 0x78),
        (0x4A, rng.byte() % 154),
        (0x4B, wx(rng)),
        (0x40, lcdc(rng)),
        (0xFF, rng.pick(&[0u8, 1, 3])),
    ] {
        code.extend(ldh(reg, val));
    }
    code.push(0xFB);
    while code.len() < 0x3000 {
        code.extend(std::iter::repeat_n(0, rng.below(16) as usize));
        match rng.below(16) {
            0..=3 => code.extend(ldh(0x40, lcdc(rng))),
            4..=6 => code.extend(ldh(0x4B, wx(rng))),
            // WY を今の行か次の行にする
            7..=9 => code.extend([0xF0, 0x44, 0xC6, rng.below(2) as u8, 0xE0, 0x4A]),
            10 => code.extend(ldh(0x4A, rng.byte())),
            11 => code.extend(ldh(0x43, rng.byte())),
            12 => code.extend(ldh(rng.pick(&[0x42u8, 0x47, 0x41]), rng.byte())),
            // モード 3 の長さを読んで残す
            13..=14 => code.extend([0xF0, 0x41, 0xEA, rng.byte(), 0xC1]),
            _ if rng.below(16) == 0 => code.extend([0x3E, 0x01, 0xE0, 0x4D, 0x10, 0x00]),
            _ => code.extend([0x06, rng.below(200) as u8, 0x05, 0x20, 0xFD]),
        }
    }
    code.extend([0xC3, 0x50, 0x01]);
    for b in &mut rom[0x3800..0x4000] {
        *b = rng.byte();
    }
    rom[0x150..0x150 + code.len()].copy_from_slice(&code);
    rom
}

#[test]
fn run_frame_matches_step_with_window_changes() {
    let (base, count) = (env_or("FUZZ_BASE", 1), env_or("FUZZ_SEEDS", default_seeds() / 5));
    let seeds: Vec<u64> = (base..base + count).collect();
    let compared = sum_over_seeds(&seeds, |seed| {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        compare_frames(&build_window_rom(&mut rng), seed)
    });
    assert_eq!(compared as u64, count * FRAMES as u64);
}

/// OAM DMA の転送中に、HRAM のプログラムから読み書き・HALT・転送のやり直し・バンクの切り替えをするプログラム。
/// 乱数の命令列は ROM で動くため、ROM や WRAM からの転送が始まると、競合で命令が化けて長く続かない。
fn build_oam_dma_rom(rng: &mut Rng) -> Vec<u8> {
    const ROUTINES: usize = 0x1000;
    const ROUTINE_LEN: usize = 0x58;
    const COUNT: usize = 48;
    /// A の値を残す HRAM の番地
    const RESULTS: u32 = 0x88;
    /// ルーチンを置く HRAM の番地
    const HRAM: u8 = 0xA0;

    // 転送中に割り込むと、この乱数を命令として実行する。CPU が止まって後の検査が無意味にならないよう、
    // 未定義命令は除く
    let mut rom: Vec<u8> = (0..ROM_BANKS * 0x4000)
        .map(|_| match rng.byte() {
            0xD3 | 0xDB | 0xDD | 0xE3 | 0xE4 | 0xEB | 0xEC | 0xED | 0xF4 | 0xFC | 0xFD => 0x00,
            byte => byte,
        })
        .collect();
    for v in (0x40..=0x60).step_by(8) {
        rom[v] = 0xD9;
    }
    rom[0x100..0x103].copy_from_slice(&[0xC3, 0x50, 0x01]);
    rom[0x143] = rng.pick(&[0x00u8, 0x80, 0x80]);
    let ldh = |reg: u8, val: u8| [0x3E, val, 0xE0, reg];
    let page = |rng: &mut Rng| {
        rng.pick(&[0x00u8, 0x20, 0x40, 0x7F, 0x80, 0x9F, 0xA0, 0xBF, 0xC0, 0xD0, 0xDF, 0xE0, 0xF0, 0xFE, 0xFF])
    };

    let mut code = vec![0x31, 0xF0, 0xDF];
    for (reg, val) in [
        (0x07, 0x04 | rng.byte()),
        (0x45, rng.byte() % 154),
        (0x41, rng.byte() & 0x78),
        (0x40, rng.byte() | 0x83),
        (0xFF, rng.pick(&[1u8, 3, 7])),
        (0x26, 0x80),
        (0x25, 0xFF),
        (0x24, 0x77),
    ] {
        code.extend(ldh(reg, val));
    }
    let start = 0x150 + code.len() as u16;
    for i in 0..COUNT {
        let mut routine = vec![];
        routine.extend(ldh(0x46, page(rng)));
        while routine.len() < ROUTINE_LEN - 24 {
            let [lo, hi] = [rng.byte(), page(rng).wrapping_add(rng.below(2) as u8)];
            // 0xFF00 以降への書き込みは、LCD やルーチン自体を壊すので避ける
            let write_hi = hi.min(0xFE);
            match rng.below(12) {
                0..=2 => routine.extend([0xFA, lo, hi, 0xE0, (RESULTS + rng.below(16)) as u8]),
                3..=4 => routine.extend([0xEA, lo, write_hi]),
                // LD SP,nn / POP DE か PUSH DE / LD SP,0xDFF0
                5 => routine.extend([0x31, lo, hi, 0xD1, 0x31, 0xF0, 0xDF]),
                6 => routine.extend([0x31, lo, write_hi, 0xD5, 0x31, 0xF0, 0xDF]),
                7 => routine.extend([0xF3, 0xAF, 0xE0, 0x0F, 0x76, 0x00]),
                8 => routine.extend(ldh(0x46, page(rng))),
                9 => routine.extend(ldh(rng.pick(&[0x4Fu8, 0x70, 0x12]), rng.byte())),
                10 => routine.extend(std::iter::repeat_n(0, rng.below(8) as usize)),
                _ => {
                    // B か D で待つ
                    let r = rng.pick(&[0u8, 2]);
                    routine.extend([0x06 | r << 3, 1 + rng.below(30) as u8, 0x05 | r << 3, 0x20, 0xFD]);
                }
            }
        }
        // 途中で何をしていても転送が終わるだけ待つ
        routine.extend([0x3E, 0x2C, 0x3D, 0x20, 0xFD, 0xC9]);
        assert!(routine.len() <= ROUTINE_LEN);
        let at = ROUTINES + i * ROUTINE_LEN;
        rom[at..at + routine.len()].copy_from_slice(&routine);

        // ルーチンを HRAM に写して呼ぶ
        let [lo, hi] = (at as u16).to_le_bytes();
        code.extend([0x21, lo, hi, 0x0E, HRAM, 0x06, routine.len() as u8]);
        code.extend([0x2A, 0xE2, 0x0C, 0x05, 0x20, 0xFA]);
        code.extend([rng.pick(&[0xF3u8, 0xF3, 0xFB]), 0xCD, HRAM, 0xFF, 0xF3]);
        if rng.below(16) == 0 {
            code.extend([0x3E, 0x01, 0xE0, 0x4D, 0x10, 0x00]);
        }
    }
    code.push(0xC3);
    code.extend(start.to_le_bytes());
    assert!(0x150 + code.len() <= ROUTINES);
    rom[0x150..0x150 + code.len()].copy_from_slice(&code);
    rom
}

#[test]
fn run_frame_matches_step_during_oam_dma() {
    let (base, count) = (env_or("FUZZ_BASE", 1), env_or("FUZZ_SEEDS", default_seeds() / 5));
    let seeds: Vec<u64> = (base..base + count).collect();
    let compared = sum_over_seeds(&seeds, |seed| {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        compare_frames(&build_oam_dma_rom(&mut rng), seed)
    });
    assert!(compared as u64 >= count * FRAMES as u64 / 2, "only {compared} frames compared");
}

#[test]
fn apu_advance_matches_emulate_cycle_on_random_writes() {
    use crate::apu::Apu;
    let (base, seeds) = (env_or("FUZZ_BASE", 1), env_or("FUZZ_SEEDS", 1000));
    for case in base..base + seeds {
        let mut rng = Rng(case.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let (mut reference, mut fast) = (Apu::new(), Apu::new());
        reference.write(0xFF26, 0x80);
        fast.write(0xFF26, 0x80);
        for _ in 0..12 {
            let reg = 0xFF10 + rng.below(0x30) as u16;
            let val = if reg == 0xFF26 { 0x80 } else { rng.byte() };
            reference.write(reg, val);
            fast.write(reg, val);
            if rng.below(3) == 0 {
                reference.clock_frame_sequencer();
                fast.clock_frame_sequencer();
            }
            let n = 1 + rng.below(1200);
            let (mut a, mut b) = (Samples::default(), Samples::default());
            for _ in 0..n {
                if let Some((l, r)) = reference.emulate_cycle() {
                    a.push(l, r);
                }
            }
            fast.advance(n, &mut b);
            assert!(a.0 == b.0, "case={case} reg={reg:#06x} val={val:#04x} n={n}");
        }
    }
}

/// HDMA のブロック一括転送が、1 バイトずつの読み出し・書き込みと一致すること。
/// `step()` と `run_frame()` は同じ転送処理を共有するため、両者の突き合わせでは誤りを検出できない。
#[test]
fn hdma_block_copy_matches_bytewise_transfer() {
    let mut rng = Rng(0xD1A5);
    let rom: Vec<u8> = (0..ROM_BANKS * 0x4000).map(|_| rng.byte()).collect();
    for case in 0..4000 {
        let ram: Vec<u8> = (0..0x2000).map(|_| rng.byte()).collect();
        let cart = |bank| BankedCart { rom: rom.clone(), ram: ram.clone(), bank };
        let bank = 1 + rng.below(3) as usize;
        let mut expected = Mmu::new(Bootrom::disabled(), cart(bank));
        let mut actual = Mmu::new(Bootrom::disabled(), cart(bank));

        let lcd_cycles = rng.below(114); // LCD OFF / Mode 2 / Mode 3 / Mode 0 のいずれかで転送する
        let (vbk, svbk) = (rng.byte(), rng.byte());
        // 転送元は 0xE000 以上（WRAM のエコー）、転送先は VRAM 末尾を超える場合も含む
        let (src, dst) = (rng.next() as u16 & 0xFFF0, rng.next() as u16 & 0x1FF0);
        let blocks = 1 + if rng.below(4) == 0 { rng.below(128) } else { rng.below(8) } as u16;
        let seed = rng.next() as u64 | 1;
        for m in [&mut expected, &mut actual] {
            m.set_cgb_mode(true);
            let mut fill = Rng(seed);
            for v in 0..8 {
                m.write(0xFF70, v);
                m.write(0xFF4F, v);
                for _ in 0..64 {
                    m.write(0x8000 + fill.below(0x2000) as u16, fill.byte());
                    m.write(0xC000 + fill.below(0x2000) as u16, fill.byte());
                }
            }
            m.write(0xFF4F, vbk);
            m.write(0xFF70, svbk);
            if lcd_cycles > 0 {
                m.write(0xFF40, 0x80);
                (0..lcd_cycles).for_each(|_| _ = m.ppu.emulate_cycle());
            }
        }

        for i in 0..blocks * 16 {
            let addr = src.wrapping_add(i);
            let byte = expected.read(if addr >= 0xE000 { addr - 0x2000 } else { addr });
            expected.ppu.write(0x8000 | (dst + i), byte);
        }
        for (reg, val) in [(0xFF51, src >> 8), (0xFF52, src), (0xFF53, dst >> 8), (0xFF54, dst)] {
            actual.write(reg, val as u8);
        }
        actual.write(0xFF55, blocks as u8 - 1);

        assert!(
            expected.ppu.memory_snapshot() == actual.ppu.memory_snapshot(),
            "case={case} src={src:#06x} dst={dst:#06x} blocks={blocks} lcd={lcd_cycles}"
        );
    }
}
