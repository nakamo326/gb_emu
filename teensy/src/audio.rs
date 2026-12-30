/// I2S オーディオ出力 (MAX98357A 向け, SAI2 TX)。
///
/// # ピン割り当て (Teensy 4.1, SAI2 TX)
///
/// | 信号          | Teensy ピン | パッド       | 備考                                                   |
/// |--------------|------------|-------------|--------------------------------------------------------|
/// | SAI2_TX_DATA | 2          | GPIO_EMC_04 | MAX98357A DIN (Left L4)                                |
/// | SAI2_TX_SYNC | 3          | GPIO_EMC_05 | MAX98357A LRC (Left L5)                                |
/// | SAI2_TX_BCLK | 4          | GPIO_EMC_06 | MAX98357A BCLK (Left L6)                               |
/// | SAI2_MCLK    | 33         | GPIO_EMC_07 | 未接続。API 要件で渡すだけで、real-cart では初期化後に A15 (GPIO) へ復帰 |
///
/// L4–L6 に 3 本連続配置し、Display (P8–P13) から物理的に隔離している。
///
/// # クロック
///
/// `teensy4-bsp` は PLL4 (Audio PLL = 677,635,200 Hz) と SAI2 クロックゲートを有効化するが、
/// SAI2 のクロックルート自体は未設定のため `SaiAudio::new` 内で PLL4 / prediv(4) / podf(15)
/// = 11,293,920 Hz を明示設定する (BSP の SAI1 と同一)。
/// bclk_div(8) → BCLK = 11,293,920 / 8 ≈ 1,411,740 Hz ≈ 44100 × 32 ✓
///
/// # アーキテクチャ
///
/// `push()` はリングバッファ (1024 フレーム ≈ 23ms) に書き込む。
/// SAI2 割り込みが FIFO が枯渇するたびにリングバッファから FIFO を補充する。
///
/// # ペーシング (オーディオマスター同期)
///
/// APU の生成レート (実時間換算 44100 Hz) と SAI の実消費レート
/// (MCLK/8/32 ≈ 44116.9 Hz) は一致しないため、ドロップ方式ではバッファが
/// 必ず空近傍の平衡点に落ち、わずかなジッタが毎回無音ギャップになる。
/// そこで `push()` はバッファ満杯時に 1 スロット空くまでスピン待機する。
/// これでエミュレーション全体が DAC の実レートにロックされ、バッファは
/// 常時ほぼ満杯 (≈23ms のヘッドルーム) を維持する。main ループの DWT 締切は
/// セーフティキャップとしてのみ機能する (main.rs 参照)。
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicU16, AtomicU32, Ordering};

use teensy4_bsp as bsp;
use bsp::hal::ccm::{self, clock_gate};
use bsp::hal::iomuxc::{
    self, consts::U2, sai as iomuxc_sai, Config, DriveStrength, SlewRate, Speed,
};
use bsp::hal::sai::{bclk_div, Interrupts, PackingNone, Pins as SaiPins, Sai, SaiConfig, Status, Tx};
use bsp::ral;

use gb_core::platform::AudioSink;

/// GPT1 (1MHz = 1µs/tick, WFI 中も動作) の現在カウンタ値を読む。
#[inline(always)]
fn gpt1_us() -> u32 {
    // Safety: main 側で GPT1 を 1MHz フリーラン設定済み。CNT の読み取りは副作用なし。
    unsafe { ral::read_reg!(ral::gpt, ral::gpt::GPT1, CNT) }
}

type SaiTx = Tx<2, 16, 2, PackingNone>;

// --- SAI TX (main で初期化後は割り込みハンドラのみが使用) ---
struct SaiCell(UnsafeCell<Option<SaiTx>>);
unsafe impl Sync for SaiCell {}
static SAI_TX: SaiCell = SaiCell(UnsafeCell::new(None));

// --- SPSC リングバッファ (producer = push, consumer = SAI2 割り込み) ---
const RING_SIZE: usize = 1024; // 2 の累乗

struct RingBuf {
    data: UnsafeCell<[u16; RING_SIZE * 2]>, // L/R インターリーブ
    head: AtomicU16,                         // producer が進める
    tail: AtomicU16,                         // consumer が進める
}
unsafe impl Sync for RingBuf {}

static RING: RingBuf = RingBuf {
    data: UnsafeCell::new([0u16; RING_SIZE * 2]),
    // head を RING_SIZE から開始し、全スロットをサイレンス済み扱いで「満杯」から始める。
    // 起動直後からペーシングが効き、バッファ充填中のアンダーラン (プチプチ音) を避ける。
    head: AtomicU16::new(RING_SIZE as u16),
    tail: AtomicU16::new(0),
};

// push() が WFI スリープ／ペーシング待ちに費やした累積時間 [µs] (負荷計測から除外するため)。
static BLOCKED_US: AtomicU32 = AtomicU32::new(0);
// SAI 停止検出後 true: 以降 push() は待たずにドロップする (エミュ全体のハング防止)。
static PACING_DISABLED: AtomicBool = AtomicBool::new(false);
// consumer は約 227µs ごとに FIFO 割り込みで 10 フレームまとめて補充する。2ms 待って空かなければ SAI 停止とみなす。
const STALL_TIMEOUT_US: u32 = 2_000;

// 出力音量 (0.0-1.0)。
const VOLUME: f32 = 0.2;

// SAI2 クロック分周 (BSP の SAI1 と同一: PLL4 / 4 / 15 = 11,293,920 Hz)。
const SAI2_CLK_PREDIVIDER: u32 = 4;
const SAI2_CLK_DIVIDER: u32 = 15;

// SAI 出力ピンのエッジを鈍らせ、BCLK クロストークを源で低減する pad 設定。
// 駆動強度最弱 (DSE=1=150Ω)・SPEED 低・スルーレート遅・プル/キーパーなし (= 0x0008)。
// BCLK は 1.4MHz なのでエッジが緩くても I2S 動作・音質に影響しない。
const SOFT_SAI_CFG: Config = Config::zero()
    .set_drive_strength(DriveStrength::R0)
    .set_speed(Speed::Low)
    .set_slew_rate(SlewRate::Slow);

pub struct SaiAudio;

impl SaiAudio {
    /// SAI2 TX を初期化して `SaiAudio` を返す。
    ///
    /// - `p2`  : GPIO_EMC_04 → SAI2_TX_DATA
    /// - `p33` : GPIO_EMC_07 → SAI2_MCLK (MAX98357A 未使用、API 要件。IOMUXC_GPR1::SAI2_MCLK_DIR=0 のため無出力)
    /// - `p4`  : GPIO_EMC_06 → SAI2_TX_BCLK
    /// - `p3`  : GPIO_EMC_05 → SAI2_TX_SYNC
    ///
    /// 呼び出し側で `NVIC::unmask(bsp::interrupt::SAI2)` を行うこと。
    pub fn new<Data, Mclk, Bclk, Sync>(
        ccm: &mut ral::ccm::CCM,
        sai2: ral::sai::SAI2,
        mut data: Data,
        mclk: Mclk,
        mut bclk: Bclk,
        mut sync: Sync,
    ) -> Self
    where
        Data: iomuxc_sai::Pin<U2, Signal = iomuxc_sai::TxData>,
        Mclk: iomuxc_sai::Pin<U2, Signal = iomuxc_sai::Mclk>,
        Bclk: iomuxc_sai::Pin<U2, Signal = iomuxc_sai::TxBclk>,
        Sync: iomuxc_sai::Pin<U2, Signal = iomuxc_sai::TxSync>,
    {
        // SAI2 クロックルートを Audio PLL (PLL4) 由来に設定 (BSP は SAI1 のみ設定するため)。
        clock_gate::sai::<2>().set(ccm, clock_gate::OFF);
        ccm::sai_clk::set_selection::<2>(ccm, ccm::sai_clk::Selection::Pll4);
        ccm::sai_clk::set_predivider::<2>(ccm, SAI2_CLK_PREDIVIDER);
        ccm::sai_clk::set_divider::<2>(ccm, SAI2_CLK_DIVIDER);
        clock_gate::sai::<2>().set(ccm, clock_gate::ON);

        // sai::prepare は mux/daisy のみ触り PAD_CTL を上書きしないため、ここでエッジを鈍らせる。
        iomuxc::configure(&mut data, SOFT_SAI_CFG);
        iomuxc::configure(&mut bclk, SOFT_SAI_CFG);
        iomuxc::configure(&mut sync, SOFT_SAI_CFG);

        // from_tx() が内部で sai::prepare() を呼び出してピンの IOMUXC を設定する。
        let sai = Sai::from_tx(
            sai2,
            mclk,
            SaiPins { sync, bclk, data },
        );

        // 16-bit ステレオ、44100 Hz、bclk_div(8) で分割。
        // FIFO (32ワード = 16ステレオフレーム) のウォーターマークを 8 ワード (残 4 フレーム ≈ 91µs)
        // に下げ、割り込み 1 回あたり 10 フレームまとめて補充することで、SAI2 割り込みと WFI 復帰頻度を
        // 44.1kHz → 4.41kHz へ 10 分の 1 に削減する。
        let mut sai_cfg = SaiConfig::i2s(bclk_div(8));
        sai_cfg.tx_fifo_wm = 8;
        let (Some(mut tx), _) = sai.split::<16, 2, PackingNone>(&sai_cfg)
        else {
            panic!("SAI2 TX init failed");
        };

        // 起動直後のアンダーランを防ぐため FIFO をサイレンスで事前充填
        for _ in 0..16 {
            tx.write_frame(0, [0u16, 0u16]);
        }

        // FIFO が枯渇しかけたら割り込みで補充する
        tx.set_interrupts(Interrupts::FIFO_REQUEST);
        tx.set_enable(true);

        unsafe { *SAI_TX.0.get() = Some(tx) };

        SaiAudio
    }
}

impl SaiAudio {
    /// 直前の呼び出し以降に `push()` が WFI スリープ／ペーシング待ちに費やした時間 [µs] を返し 0 に戻す。
    /// main ループがフレーム負荷計測 (record_work) から待機時間を除外するために使う。
    pub fn take_blocked_us() -> u32 {
        BLOCKED_US.swap(0, Ordering::Relaxed)
    }

    /// 16bit PCM ステレオサンプルをリングバッファへ積む共通実装。
    /// バッファ満杯時は 1 スロット空くまで ARM `WFI` スリープで待機し、
    /// エミュレーションを SAI の実サンプルレートに同期させつつ消費電力を抑える。
    #[inline(always)]
    fn push_pcm(&mut self, l: u16, r: u16) {
        let head = RING.head.load(Ordering::Relaxed);
        let mut tail = RING.tail.load(Ordering::Acquire);

        if head.wrapping_sub(tail) as usize >= RING_SIZE {
            if PACING_DISABLED.load(Ordering::Relaxed) {
                return; // フェイルセーフモード: 従来どおりドロップ
            }
            let start_us = gpt1_us();
            loop {
                // 割り込み競合を防いだレースフリー WFI:
                // PRIMASK=1 でも NVIC ペンディング割り込み (SAI2 / USB_OTG1) で WFI は即復帰する。
                cortex_m::interrupt::disable();
                tail = RING.tail.load(Ordering::Acquire);
                if (head.wrapping_sub(tail) as usize) < RING_SIZE {
                    unsafe { cortex_m::interrupt::enable() };
                    break;
                }
                if gpt1_us().wrapping_sub(start_us) > STALL_TIMEOUT_US {
                    unsafe { cortex_m::interrupt::enable() };
                    PACING_DISABLED.store(true, Ordering::Relaxed);
                    log::warn!("SAI2 stalled: audio pacing disabled");
                    return;
                }
                cortex_m::asm::dsb();
                cortex_m::asm::wfi();
                unsafe { cortex_m::interrupt::enable() };
            }
            BLOCKED_US.fetch_add(gpt1_us().wrapping_sub(start_us), Ordering::Relaxed);
        }

        let idx = (head as usize & (RING_SIZE - 1)) * 2;
        unsafe {
            let buf = &mut *RING.data.get();
            buf[idx] = l;
            buf[idx + 1] = r;
        }
        RING.head.store(head.wrapping_add(1), Ordering::Release);
    }

    /// 同一 PCM16 ステレオフレーム `(l, r)` を `count` 個まとめてリングバッファへ書き込む。
    /// 空きスロットがある間は 1 回の head/tail ロード＋ストアで一括充填し、満杯時のみ `push_pcm` でペーシング待機する。
    #[inline(always)]
    fn push_pcm_repeat(&mut self, l: u16, r: u16, mut count: u32) {
        while count > 0 {
            let head = RING.head.load(Ordering::Relaxed);
            let tail = RING.tail.load(Ordering::Acquire);
            let used = head.wrapping_sub(tail) as usize;
            let free = RING_SIZE.saturating_sub(used);
            if free == 0 {
                if PACING_DISABLED.load(Ordering::Relaxed) {
                    return;
                }
                self.push_pcm(l, r);
                count -= 1;
                continue;
            }
            let n = (count as usize).min(free);
            unsafe {
                let buf = &mut *RING.data.get();
                for i in 0..n {
                    let idx = (head.wrapping_add(i as u16) as usize & (RING_SIZE - 1)) * 2;
                    buf[idx] = l;
                    buf[idx + 1] = r;
                }
            }
            RING.head.store(head.wrapping_add(n as u16), Ordering::Release);
            count -= n as u32;
        }
    }
}

/// SAI の実レート [Hz]。MCLK 11,293,920 Hz / bclk_div 8 / 32bit
#[cfg(feature = "gba")]
const SAI_RATE: u32 = 11_293_920 / 8 / 32;

/// `gba-core` の音を直線補間で SAI のレートへ直して送る。
#[cfg(feature = "gba")]
pub struct GbaResampler {
    /// 前回の最後のサンプル
    prev: [i16; 2],
    /// `prev` から次のサンプルまでの位置 (16.16 固定小数点)
    pos: u32,
}

#[cfg(feature = "gba")]
impl GbaResampler {
    const STEP: u32 = ((gba_core::apu::SAMPLE_RATE as u64 * 65536) / SAI_RATE as u64) as u32;

    pub const fn new() -> Self {
        Self { prev: [0; 2], pos: 0 }
    }

    /// リングバッファが一杯なら空くまで待つので、エミュレーションの速さは SAI に揃う。
    pub fn push(&mut self, audio: &mut SaiAudio, samples: &[[i16; 2]]) {
        for &next in samples {
            while self.pos < 0x1_0000 {
                let t = (self.pos >> 1) as i32;
                let [l, r] = [0, 1].map(|i| {
                    let (a, b) = (self.prev[i] as i32, next[i] as i32);
                    let v = a + ((b - a) * t >> 15);
                    (v * VOLUME_PCT as i32 / 100) as i16 as u16
                });
                audio.push_pcm(l, r);
                self.pos += Self::STEP;
            }
            self.pos -= 0x1_0000;
            self.prev = next;
        }
    }
}

// 整数パイプライン用の出力音量 [%] (VOLUME = 0.2 と同値)。
const VOLUME_PCT: u32 = 20;

impl AudioSink for SaiAudio {
    const BATCH_CONST_SAMPLES: bool = true;

    /// APU から呼ばれる (44100 Hz, f32 経路)。
    fn push(&mut self, left: f32, right: f32) {
        let l = ((left * VOLUME).clamp(-1.0, 1.0) * i16::MAX as f32) as i16 as u16;
        let r = ((right * VOLUME).clamp(-1.0, 1.0) * i16::MAX as f32) as i16 as u16;
        self.push_pcm(l, r);
    }

    /// APU 整数積算値を浮動小数点なしで直接 16bit PCM 化して積む高速パス。
    #[inline(always)]
    fn push_raw(&mut self, left_acc: u32, right_acc: u32, acc_n: u32) {
        let l = gb_core::apu::raw_acc_to_i16::<VOLUME_PCT>(left_acc, acc_n) as u16;
        let r = gb_core::apu::raw_acc_to_i16::<VOLUME_PCT>(right_acc, acc_n) as u16;
        self.push_pcm(l, r);
    }

    /// 一定出力スパンの `count` サンプルを 1 回の PCM 変換＋一括リング書込で送出する。
    #[inline(always)]
    fn push_raw_const(&mut self, cur_l: u32, cur_r: u32, count: u32) {
        let l = gb_core::apu::raw_const_to_i16::<VOLUME_PCT>(cur_l) as u16;
        let r = gb_core::apu::raw_const_to_i16::<VOLUME_PCT>(cur_r) as u16;
        self.push_pcm_repeat(l, r, count);
    }
}

/// SAI2 割り込みハンドラ本体。`main.rs` の `#[bsp::rt::interrupt] fn SAI2()` から呼ぶ。
///
/// FIFO_REQUEST フラグが立っている間、リングバッファから SAI FIFO に補充する。
/// リングバッファが空の場合はサイレンスで補充し、アンダーランを防ぐ。
pub(crate) fn on_sai2_interrupt() {
    let tx = unsafe {
        let Some(tx) = (*SAI_TX.0.get()).as_mut() else { return };
        tx
    };

    tx.clear_status(Status::FIFO_ERROR);

    if !tx.status().contains(Status::FIFO_REQUEST) {
        return;
    }

    // ウォーターマーク 8 ワード以下で発火 (空き >= 24 ワード = 12 ステレオフレーム)。
    // 10 フレーム (20 ワード) をまとめて補充し、次回割り込みまで約 227µs 連続スリープさせる。
    for _ in 0..10 {
        let head = RING.head.load(Ordering::Acquire);
        let tail = RING.tail.load(Ordering::Relaxed);

        let frame = if tail != head {
            let idx = (tail as usize & (RING_SIZE - 1)) * 2;
            let f = unsafe {
                let buf = &*RING.data.get();
                [buf[idx], buf[idx + 1]]
            };
            RING.tail.store(tail.wrapping_add(1), Ordering::Release);
            f
        } else {
            // バッファ空 → サイレンスで埋める
            [0u16, 0u16]
        };

        tx.write_frame(0, frame);
    }
}
