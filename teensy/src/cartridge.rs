use bsp::hal::{gpio::Port, iomuxc::gpio};
use bsp::pins::t41::{
    P0, P1, P5, P6, P7, P10, P12, P14, P15, P16, P17, P18, P19, P20, P21, P22, P23, P24, P25,
    P33, P34, P35, P36, P37, P38, P39, P40, P41,
};
use bsp::ral::{
    self,
    gpio::{GPIO2, GPIO6, GPIO7, GPIO9},
    iomuxc_gpr::IOMUXC_GPR,
};
use core::cell::Cell;
use cortex_m::{asm, peripheral::DWT};
use gb_core::platform::CartridgeBus;
use teensy4_bsp as bsp;

/// 実 GB カートリッジ リアルタイム GPIO バスドライバ (Fast GPIO 版)。
///
/// キャッシュを介さず、Game Boy CPU からのメモリアクセスごとに毎回実カートリッジの
/// アドレス・データ・制御線を直接駆動する。
///
/// **読み出しが遅くても、ROM の内容を RAM に置いて使い回す方法（バンクのコピー、命令キャッシュ、JIT）は
/// 使わない。** 本物のカートリッジを毎回読むことがこの構成の目的で、速くするだけなら ROM 埋め込み版で
/// 足りる。以前あった OCRAM のキャッシュはこの理由で撤去した (`d42ded9`)。先行発行は、次に読む番地を
/// 早めに出すだけで必ずカートリッジから読むため、これに当たらない。
///
/// i.MX RT1062 の 600MHz 直結 Fast GPIO (`GPIO6 / GPIO7 / GPIO9`) を使用し、
/// 通常の IPG 経由 `GPIO1 / GPIO2 / GPIO4` のレジスタ待機レイテンシを排除している。
///
/// # ピン割り当て (Teensy 4.1, PCB 最適化版)
///
/// | 信号    | Teensy ピン | Fast GPIO ポート / ビット | 備考 |
/// |--------|------------|-------------------------|-----|
/// | D0-D7  | 14,15,40,41,17,16,22,23 | GPIO6[18-25] | 右側連続 8bit・高速読出 |
/// | A0-A8  | 0,1,5,6,7,10,12,24,25   | GPIO6/7/9    | 左側上→下の単調配置 (P10/P12 は LPSPI4 から解放) |
/// | A9-A15 | 21,20,19,18,39,38,33    | GPIO6/9      | 右側上→下の単調配置 (A15=P33 は SAI2_MCLK 初期化後に GPIO 復帰) |
/// | /RD    | 34         | GPIO7[29]         | 右側下端 R23。U2 データバンクの DIR にも直結 |
/// | /WR    | 35         | GPIO7[28]         | 右側下端 R22 |
/// | /CS    | 36         | GPIO7[18]         | 右側下端 R21。0xA000-0xBFFF (外部 RAM) でアサート |
/// | /RESET | 37         | GPIO7[19]         | 右側下端 R20。初期化時に L→H パルスで MBC を初期化 |
///
/// # 配線の注意
///
/// - GB カートリッジは 5V 系。SN74LVC16T245 を 2 個使い、全信号を
///   VCCA=3.3V/VCCB=5V でレベル変換する (docs/real_cart_wiring.md)。
/// - A15 を省略すると MBC が外部 RAM アクセスを ROM 域 (レジスタ書き込み・ROM 選択) と
///   誤認するため、A15 は必須。
/// - CLK / AUDIO_IN は未接続でよい。
pub struct GpioCart {
    gpio6: GPIO6, // Fast mirror of GPIO1 (D0-D7, A0, A1, A7-A14)
    gpio7: GPIO7, // Fast mirror of GPIO2 (A3-A6, /RD, /WR, /CS, /RESET)
    gpio9: GPIO9, // Fast mirror of GPIO4 (A2, A15)
    /// 1 バイト先行アドレス発行中の ROM 番地 (`0..=0x7FFF`)。未発行 (`/RD=H`) なら `PREFETCH_NONE`。
    prefetch_addr: Cell<u32>,
    /// 先行発行で `/RD=L` をアサートした直後の `DWT::cycle_count()`。
    prefetch_dwt: Cell<u32>,
}

/// 信号名で束ねたカートリッジ用ピン。
pub struct CartPins {
    pub d0: P14,
    pub d1: P15,
    pub d2: P40,
    pub d3: P41,
    pub d4: P17,
    pub d5: P16,
    pub d6: P22,
    pub d7: P23,
    pub a0: P0,
    pub a1: P1,
    pub a2: P5,
    pub a3: P6,
    pub a4: P7,
    pub a5: P10,
    pub a6: P12,
    pub a7: P24,
    pub a8: P25,
    pub a9: P21,
    pub a10: P20,
    pub a11: P19,
    pub a12: P18,
    pub a13: P39,
    pub a14: P38,
    pub a15: P33,
    pub n_rd: P34,
    pub n_wr: P35,
    pub n_cs: P36,
    pub n_reset: P37,
}

/// `CartPins` のフィールドが指すピンの (GPIO ポート番号 1/2/4, ビット位置) を型から求める。
/// Fast GPIO では 1→GPIO6, 2→GPIO7, 4→GPIO9 に対応する。
const fn gpio_bit<const PORT: u8, P: gpio::Pin<PORT>>(_: fn(&CartPins) -> &P) -> (u8, u32) {
    (PORT, P::OFFSET)
}

const DATA_MAP: [(u8, u32); 8] = [
    gpio_bit(|p| &p.d0),
    gpio_bit(|p| &p.d1),
    gpio_bit(|p| &p.d2),
    gpio_bit(|p| &p.d3),
    gpio_bit(|p| &p.d4),
    gpio_bit(|p| &p.d5),
    gpio_bit(|p| &p.d6),
    gpio_bit(|p| &p.d7),
];

const ADDR_MAP: [(u8, u32); 16] = [
    gpio_bit(|p| &p.a0),
    gpio_bit(|p| &p.a1),
    gpio_bit(|p| &p.a2),
    gpio_bit(|p| &p.a3),
    gpio_bit(|p| &p.a4),
    gpio_bit(|p| &p.a5),
    gpio_bit(|p| &p.a6),
    gpio_bit(|p| &p.a7),
    gpio_bit(|p| &p.a8),
    gpio_bit(|p| &p.a9),
    gpio_bit(|p| &p.a10),
    gpio_bit(|p| &p.a11),
    gpio_bit(|p| &p.a12),
    gpio_bit(|p| &p.a13),
    gpio_bit(|p| &p.a14),
    gpio_bit(|p| &p.a15),
];

const DATA_SHIFT: u32 = DATA_MAP[0].1;
const DATA_MASK: u32 = 0xFF << DATA_SHIFT;

// バスの読み書きを 1 回のレジスタアクセスで済ませるため、ピンの選び方に課している条件。
const _: () = {
    let mut i = 0;
    while i < 8 {
        assert!(
            DATA_MAP[i].0 == 1 && DATA_MAP[i].1 == DATA_SHIFT + i as u32,
            "D0-D7 は GPIO1 の連続した 8 ビットに昇順で並べる",
        );
        i += 1;
    }
    let mut i = 0;
    while i < 16 {
        let (port, _) = ADDR_MAP[i];
        assert!(i < 8 || port != 2, "A8-A15 は GPIO2 に置けない (G2_HI_LUT を持たない)");
        assert!(port != 4 || i == 2 || i == 15, "GPIO4 に置けるのは A2 と A15 だけ");
        i += 1;
    }
    assert!(ADDR_MAP[2].0 == 4 && ADDR_MAP[2].1 == 8, "set_address_full() は A2=GPIO4[8] を前提とする");
    assert!(ADDR_MAP[15].0 == 4 && ADDR_MAP[15].1 == 7, "set_address_full() は A15=GPIO4[7] を前提とする");
};

const fn port_mask(port: u8) -> u32 {
    let mut mask = 0;
    let mut i = 0;
    while i < 16 {
        if ADDR_MAP[i].0 == port {
            mask |= 1 << ADDR_MAP[i].1;
        }
        i += 1;
    }
    mask
}

const fn build_byte_lut(port: u8, shift: usize) -> [u32; 256] {
    let mut lut = [0u32; 256];
    let mut byte = 0usize;
    while byte < 256 {
        let mut bits = 0u32;
        let mut bit = 0usize;
        while bit < 8 {
            if (byte & (1 << bit)) != 0 {
                let (p, gpio_bit) = ADDR_MAP[shift + bit];
                if p == port {
                    bits |= 1 << gpio_bit;
                }
            }
            bit += 1;
        }
        lut[byte] = bits;
        byte += 1;
    }
    lut
}

const GPIO1_ADDR_MASK: u32 = port_mask(1);
const GPIO2_ADDR_MASK: u32 = port_mask(2);
const GPIO4_ADDR_MASK: u32 = port_mask(4);

// GPIO2/GPIO7 には上位アドレス線 (A8-A15) が無いため G2_LO_LUT のみ。
// GPIO4/GPIO9 は A2(bit8) と A15(bit7) の 2 本だけなので直接ビット操作する。
const A15_BIT: u32 = 1 << ADDR_MAP[15].1;

static G1_LO_LUT: [u32; 256] = build_byte_lut(1, 0);
static G1_HI_LUT: [u32; 256] = build_byte_lut(1, 8);
static G2_LO_LUT: [u32; 256] = build_byte_lut(2, 0);

/// 制御線のビット。4 本とも GPIO2 にないとコンパイルできない。
const fn ctrl_bit<P: gpio::Pin<2>>(_: fn(&CartPins) -> &P) -> u32 {
    1 << P::OFFSET
}

const N_RD: u32 = ctrl_bit(|p| &p.n_rd);
const N_WR: u32 = ctrl_bit(|p| &p.n_wr);
const N_CS: u32 = ctrl_bit(|p| &p.n_cs);
const N_RESET: u32 = ctrl_bit(|p| &p.n_reset);
const CTRL_MASK: u32 = N_RD | N_WR | N_CS | N_RESET;

/// 8 バイトアライン固定の精密サイクル待機 (Cortex-M7 上 2.0 cycle/iter)。
/// `cortex-m 0.7.7` の `__delay` はリンカ配置により 1〜2 倍にブレるため、
/// `.p2align 3` を明示した自前ループでビルド非依存の安定タイミングを保証する。
#[inline(never)]
fn delay_exact(iters: u32) {
    unsafe {
        core::arch::asm!(
            ".p2align 3",
            "2:",
            "subs {0}, #1",
            "bne 2b",
            inout(reg) iters => _,
            options(nomem, nostack),
        );
    }
}

/// ROM 読出 (0x0000-0x7FFF) のセットアップ／アクセス待ち (@600MHz, 2.0 cyc/iter)。
/// 実機ブレッドボード実測の限界 ≈173ns に対し、s=5 (10cyc) + a=52 (104cyc) + GPIO/呼出 (≈25cyc)
/// = 合計 ≈139cyc (≈232ns) の安全マージン (+59ns) を確保しつつ最速駆動する。
const ROM_SETUP_ITERS: u32 = 5;
const ROM_ACCESS_ITERS: u32 = 52;

/// 先行アドレス発行時の `/RD=L` 確定 (`dsb`) から `PSR` サンプルまでに必要な最小 CPU サイクル数。
/// 非パイプライン時の `delay_exact(ROM_ACCESS_ITERS)` (104cyc + 呼出 ≈4cyc = 108cyc) 以上を保証し、
/// さらに +4cyc の余裕を持たせた 112cyc (≈187ns @600MHz)。
const ROM_ACCESS_CYCLES: u32 = ROM_ACCESS_ITERS * 2 + 8;

/// 先行発行中の `/RD=L` を解除してから `write()` で D0-D7 を出力化するまでのターンアラウンド待ち。
/// Mask ROM の出力ハイインピーダンス化 (`t_DF` ≤70ns) と 74LVC16T245 の方向切替 (`DIR=/RD`, ≤10ns)
/// 完了を保証する 30 iters = 60cyc (100ns @600MHz)。
const ROM_BUS_TURNAROUND_ITERS: u32 = 30;

/// 先行アドレス未発行（`/RD=H`）を示す番兵値。
const PREFETCH_NONE: u32 = u32::MAX;

/// 外部 RAM 読出・MBC/SRAM 書込のセットアップ／アクセス／ホールド／リカバリ待ち (@600MHz)。
/// 発生頻度が極めて低いため、電池バックアップ SRAM 保護と確実なラッチを優先し余裕値とする。
const SETUP_DELAY: u32 = 30;
const ACCESS_DELAY: u32 = 180;
const WRITE_HOLD_DELAY: u32 = 60;
const READ_RECOVERY_DELAY: u32 = 30;

/// /RESET の L 保持時間と解除後の安定待ち (1ms @600MHz)。
const RESET_DELAY: u32 = 600_000;

/// `mask` 内のビットを `bits` の値にする。DR の read-modify-write を避け、
/// 同じポートの他ピンと干渉しない。
macro_rules! put_bits {
    ($gpio:expr, $mask:expr, $bits:expr) => {{
        ral::write_reg!(ral::gpio, $gpio, DR_CLEAR, $mask & !$bits);
        ral::write_reg!(ral::gpio, $gpio, DR_SET, $bits);
    }};
}

impl GpioCart {
    /// ピンを Fast GPIO (GPIO6/7/9) に設定し、カートリッジにリセットパルスを与える。
    ///
    /// `pins.a15` (p33) は SAI2 の MCLK にも割り当てられているため、
    /// オーディオ初期化 **後** に呼んで GPIO へ切り替え直すこと。
    /// また、1 バイト先行アドレス発行の経過時間計測に `DWT::cycle_count()` を使用するため、
    /// 事前に `cp.DWT.enable_cycle_counter()` を有効化しておくこと。
    pub fn new(
        gpio1: &mut Port<1>,
        gpio2: &mut Port<2>,
        gpio4: &mut Port<4>,
        pins: CartPins,
    ) -> Self {
        // 出力へ切り替えた瞬間に制御線が L (アサート) で出ないよう、GPIO2 側にも先に H を書いておく。
        unsafe {
            let gpio2_raw = GPIO2::instance();
            ral::write_reg!(ral::gpio, gpio2_raw, DR_SET, N_RD | N_WR | N_CS);
            ral::write_reg!(ral::gpio, gpio2_raw, DR_CLEAR, N_RESET);
        }

        // 1. まず BSP の Port<1/2/4> で全ピンの IOMUXC ALT5 (GPIO 機能) とパッド設定を確定する。
        let CartPins {
            d0, d1, d2, d3, d4, d5, d6, d7,
            a0, a1, a2, a3, a4, a5, a6, a7, a8, a9, a10, a11, a12, a13, a14, a15,
            n_rd, n_wr, n_cs, n_reset,
        } = pins;
        gpio1.input(d0);
        gpio1.input(d1);
        gpio1.input(d2);
        gpio1.input(d3);
        gpio1.input(d4);
        gpio1.input(d5);
        gpio1.input(d6);
        gpio1.input(d7);
        gpio1.output(a0);
        gpio1.output(a1);
        gpio4.output(a2);
        gpio2.output(a3);
        gpio2.output(a4);
        gpio2.output(a5);
        gpio2.output(a6);
        gpio1.output(a7);
        gpio1.output(a8);
        gpio1.output(a9);
        gpio1.output(a10);
        gpio1.output(a11);
        gpio1.output(a12);
        gpio1.output(a13);
        gpio1.output(a14);
        gpio4.output(a15);
        gpio2.output(n_rd);
        gpio2.output(n_wr);
        gpio2.output(n_cs);
        gpio2.output(n_reset);

        // Safety: 以後このドライバはカート担当ビットだけを Fast GPIO (GPIO6/7/9) 経由で操作する。
        // ディスプレイ DC (P9) やボタン入力は引き続き GPIO1/2/3/4 側に残るため干渉しない。
        let cart = unsafe {
            let gpio6 = GPIO6::instance();
            let gpio7 = GPIO7::instance();
            let gpio9 = GPIO9::instance();

            // 2. Fast GPIO へ切り替える前に、出力値と入出力方向 (GDIR) を確定させておく。
            //    制御線は /RD=/WR=/CS=H、/RESET=L にしてリセットを開始。A15=L を初期状態とする。
            ral::write_reg!(ral::gpio, gpio7, DR_SET, N_RD | N_WR | N_CS);
            ral::write_reg!(ral::gpio, gpio7, DR_CLEAR, N_RESET);
            ral::write_reg!(ral::gpio, gpio9, DR_CLEAR, A15_BIT);
            ral::modify_reg!(ral::gpio, gpio6, GDIR, |d| (d & !DATA_MASK) | GPIO1_ADDR_MASK);
            ral::modify_reg!(ral::gpio, gpio7, GDIR, |d| d | GPIO2_ADDR_MASK | CTRL_MASK);
            ral::modify_reg!(ral::gpio, gpio9, GDIR, |d| d | GPIO4_ADDR_MASK);

            // 3. IOMUXC_GPR26/27/29 でカート担当ピンだけを Fast GPIO (GPIO6/7/9) へ接続。
            let gpr = IOMUXC_GPR::instance();
            ral::modify_reg!(ral::iomuxc_gpr, gpr, GPR26, |v| v | GPIO1_ADDR_MASK | DATA_MASK);
            ral::modify_reg!(ral::iomuxc_gpr, gpr, GPR27, |v| v | GPIO2_ADDR_MASK | CTRL_MASK);
            ral::modify_reg!(ral::iomuxc_gpr, gpr, GPR29, |v| v | GPIO4_ADDR_MASK);
            asm::dsb();
            asm::isb();

            Self {
                gpio6,
                gpio7,
                gpio9,
                prefetch_addr: Cell::new(PREFETCH_NONE),
                prefetch_dwt: Cell::new(0),
            }
        };

        asm::delay(RESET_DELAY);
        ral::write_reg!(ral::gpio, cart.gpio7, DR_SET, N_RESET);
        asm::delay(RESET_DELAY);

        cart
    }

    #[inline(always)]
    fn set_address_full(&self, addr: u16) {
        let lo = (addr & 0xFF) as usize;
        let hi = (addr >> 8) as usize;
        ral::write_reg!(ral::gpio, self.gpio6, DR, G1_LO_LUT[lo] | G1_HI_LUT[hi]);
        put_bits!(self.gpio7, GPIO2_ADDR_MASK, G2_LO_LUT[lo]);
        let g9 = (((addr as u32) & 4) << 6) | (((addr as u32) & 0x8000) >> 8);
        ral::write_reg!(ral::gpio, self.gpio9, DR, g9);
    }

    /// 先行アドレス発行中であれば `/RD = H` へ戻し未発行状態にする。実際に解除したら `true`。
    #[inline(always)]
    fn disarm_prefetch(&self) -> bool {
        if self.prefetch_addr.get() != PREFETCH_NONE {
            ral::write_reg!(ral::gpio, self.gpio7, DR_SET, N_RD);
            self.prefetch_addr.set(PREFETCH_NONE);
            true
        } else {
            false
        }
    }

    /// ROM 番地 `addr` (`< 0x8000`) のアドレスを出力し、セットアップ待ち後に `/RD = L` を先行発行する。
    /// 前提: `/RD = H` であること。
    #[inline(always)]
    fn issue_rom_prefetch(&self, addr: u16) {
        let lo = (addr & 0xFF) as usize;
        let hi = (addr >> 8) as usize;
        let g2 = G2_LO_LUT[lo];
        ral::write_reg!(ral::gpio, self.gpio6, DR, G1_LO_LUT[lo] | G1_HI_LUT[hi]);
        ral::write_reg!(ral::gpio, self.gpio7, DR, g2 | CTRL_MASK);
        ral::write_reg!(ral::gpio, self.gpio9, DR, ((addr as u32) & 4) << 6);
        delay_exact(ROM_SETUP_ITERS);
        ral::write_reg!(ral::gpio, self.gpio7, DR, g2 | (N_WR | N_CS | N_RESET));
        // `/RD=L` 出力が Fast GPIO へ到達した後に DWT 時刻を記録する。
        asm::dsb();
        self.prefetch_dwt.set(DWT::cycle_count());
        self.prefetch_addr.set(addr as u32);
    }

    /// ROM 域 (`0x0000..=0x7FFF`) の 1 バイト先行アドレス発行（パイプライン）読出。
    ///
    /// - HIT (`addr == prefetch_addr`): 前回発行から `DWT` で経過した CPU 計算時間を差し引き、
    ///   不足分のみ待機して即サンプルする（既に 112cyc 以上経過していれば待機ゼロ）。
    /// - MISS: 既存の `/RD=L` を解除してから通常読出する。
    /// - いずれもサンプル直後に `/RD=H` へ戻し、次の連続番地 `addr + 1` (`< 0x8000`) を
    ///   先行発行して返す。
    ///
    /// `run_fast` の各フェッチ箇所への重複展開による ITCM 膨張を防ぐため `#[inline(never)]` とする。
    #[inline(never)]
    fn read_rom_pipelined(&self, addr: u16) -> u8 {
        let val = if self.prefetch_addr.get() == addr as u32 {
            let elapsed = DWT::cycle_count().wrapping_sub(self.prefetch_dwt.get());
            if elapsed < ROM_ACCESS_CYCLES {
                let rem = ROM_ACCESS_CYCLES - elapsed;
                // 切り上げ除算で必ず iters >= 1 を保証（0 を渡すと delay_exact がアンダーフローする）。
                delay_exact((rem + 1) >> 1);
            }
            let v = (ral::read_reg!(ral::gpio, self.gpio6, PSR) >> DATA_SHIFT) as u8;
            ral::write_reg!(ral::gpio, self.gpio7, DR_SET, N_RD);
            v
        } else {
            if self.prefetch_addr.get() != PREFETCH_NONE {
                ral::write_reg!(ral::gpio, self.gpio7, DR_SET, N_RD);
            }
            let lo = (addr & 0xFF) as usize;
            let hi = (addr >> 8) as usize;
            let g2 = G2_LO_LUT[lo];
            ral::write_reg!(ral::gpio, self.gpio6, DR, G1_LO_LUT[lo] | G1_HI_LUT[hi]);
            ral::write_reg!(ral::gpio, self.gpio7, DR, g2 | CTRL_MASK);
            ral::write_reg!(ral::gpio, self.gpio9, DR, ((addr as u32) & 4) << 6);
            delay_exact(ROM_SETUP_ITERS);

            ral::write_reg!(ral::gpio, self.gpio7, DR, g2 | (N_WR | N_CS | N_RESET));
            delay_exact(ROM_ACCESS_ITERS);
            let v = (ral::read_reg!(ral::gpio, self.gpio6, PSR) >> DATA_SHIFT) as u8;
            ral::write_reg!(ral::gpio, self.gpio7, DR, g2 | CTRL_MASK);
            v
        };

        let next = addr.wrapping_add(1);
        if next < 0x8000 {
            self.issue_rom_prefetch(next);
        } else {
            self.prefetch_addr.set(PREFETCH_NONE);
        }
        val
    }

    /// 外部 RAM 域 (0xA000-0xBFFF) のアクセス中だけ /CS をアサートする (実機 GB と同じ)。
    #[inline(always)]
    fn select_ram(&self, addr: u16, assert: bool) {
        if addr >= 0xA000 {
            if assert {
                ral::write_reg!(ral::gpio, self.gpio7, DR_CLEAR, N_CS);
            } else {
                ral::write_reg!(ral::gpio, self.gpio7, DR_SET, N_CS);
                ral::write_reg!(ral::gpio, self.gpio9, DR_CLEAR, A15_BIT);
            }
        }
    }
}

impl CartridgeBus for GpioCart {
    #[inline(always)]
    fn read_rom(&self, addr: u16) -> u8 {
        self.read_rom_pipelined(addr)
    }

    #[inline(always)]
    fn cancel_prefetch(&self) {
        self.disarm_prefetch();
    }

    #[inline(always)]
    fn read(&self, addr: u16) -> u8 {
        if addr < 0x8000 {
            return self.read_rom_pipelined(addr);
        }
        self.disarm_prefetch();
        self.set_address_full(addr);
        self.select_ram(addr, true);
        asm::delay(SETUP_DELAY);

        // /RD=L で 245 の DIR が Cart→Teensy に切り替わる。データピンは常時入力なので衝突しない。
        ral::write_reg!(ral::gpio, self.gpio7, DR_CLEAR, N_RD);
        asm::delay(ACCESS_DELAY);
        let val = (ral::read_reg!(ral::gpio, self.gpio6, PSR) >> DATA_SHIFT) as u8;
        ral::write_reg!(ral::gpio, self.gpio7, DR_SET, N_RD);
        asm::delay(READ_RECOVERY_DELAY);

        self.select_ram(addr, false);
        val
    }

    fn write(&mut self, addr: u16, val: u8) {
        if self.disarm_prefetch() {
            // 先行発行中の /RD=L を解除した直後は、ROM の出力解放 (t_DF) と
            // 74LVC16T245 方向切替 (DIR=/RD) を待ってから D0-D7 を出力にする。
            delay_exact(ROM_BUS_TURNAROUND_ITERS);
        }
        self.set_address_full(addr);

        // /RD=H (DIR=Teensy→Cart) の間だけデータピンを出力にする。
        put_bits!(self.gpio6, DATA_MASK, (val as u32) << DATA_SHIFT);
        ral::modify_reg!(ral::gpio, self.gpio6, GDIR, |d| d | DATA_MASK);
        self.select_ram(addr, true);
        asm::delay(SETUP_DELAY);

        ral::write_reg!(ral::gpio, self.gpio7, DR_CLEAR, N_WR);
        asm::delay(ACCESS_DELAY);
        ral::write_reg!(ral::gpio, self.gpio7, DR_SET, N_WR);
        asm::delay(WRITE_HOLD_DELAY);

        self.select_ram(addr, false);
        ral::modify_reg!(ral::gpio, self.gpio6, GDIR, |d| d & !DATA_MASK);
    }
}
