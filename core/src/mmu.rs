use crate::apu::Apu;
use crate::bootrom::Bootrom;
use crate::hram::HRam;
use crate::input::ButtonState;
use crate::joypad::Joypad;
use crate::oam_dma::OamDma;
use crate::platform::CartridgeBus;
use crate::ppu::Ppu;
use crate::serial::Serial;
use crate::timer::Timer;
use crate::wram::WRam;

/// CPU から見たメモリバス抽象。`CartridgeBus` の具象型を型消去し、
/// CPU と命令テーブル(`ExecFn`)を非ジェネリックに保つためのトレイト。
pub trait MemoryBus {
    fn read(&self, addr: u16) -> u8;
    fn write(&mut self, addr: u16, val: u8);
    /// OAM DMA の転送中でないか、HRAM のように競合しない番地だと分かっているときの [`Self::read`]。
    #[inline(always)]
    fn read_without_conflict(&self, addr: u16) -> u8 {
        self.read(addr)
    }
    /// OAM DMA の転送中でないか、HRAM のように競合しない番地だと分かっているときの [`Self::write`]。
    #[inline(always)]
    fn write_without_conflict(&mut self, addr: u16, val: u8) {
        self.write(addr, val);
    }
    /// HRAM (`0xFF80..=0xFFFE`) 直通読み出し（`offset` は `0x80..=0xFE`）。
    #[inline(always)]
    fn read_hram(&self, offset: u8) -> u8 {
        self.read(0xFF00 | offset as u16)
    }
    /// HRAM (`0xFF80..=0xFFFE`) 直通書き込み（`offset` は `0x80..=0xFE`）。
    #[inline(always)]
    fn write_hram(&mut self, offset: u8, val: u8) {
        self.write(0xFF00 | offset as u16, val);
    }
    /// BootROM が有効（`0x0000..=0x00FF` をオーバーレイ中）か。
    #[inline(always)]
    fn bootrom_active(&self) -> bool {
        true
    }
    /// ROM 領域 (`0x0000..=0x7FFF`) の直通読み出し（BootROM 無効時のみ使用）。
    #[inline(always)]
    fn read_rom(&self, addr: u16) -> u8 {
        self.read(addr)
    }
    /// 次の Timer / PPU イベントまで値が不変で、読み出し副作用もない番地だけを読み出す。
    /// Timer・APU など時間とともに変わるレジスタは `None`（呼び出し側が周辺回路を同期して読む）。
    fn read_stable(&self, addr: u16) -> Option<u8>;
    /// 次の Timer / PPU イベントの時刻や割り込み要求に影響しない番地だけに書き込む。
    /// 影響しうるレジスタなら何もせず `false`。
    fn write_stable(&mut self, addr: u16, val: u8) -> bool;
    /// WRAM/Echo 域 (`0xC000..=0xFDFE`) の 16bit 直通読み出し（スタック操作高速化用）。
    #[inline(always)]
    fn read_wram16(&self, addr: u16) -> u16 {
        (self.read(addr) as u16) | ((self.read(addr.wrapping_add(1)) as u16) << 8)
    }
    /// WRAM/Echo 域 (`0xC000..=0xFDFE`) の 16bit 直通書き込み（スタック操作高速化用）。
    #[inline(always)]
    fn write_wram16(&mut self, addr: u16, val: u16) {
        self.write(addr.wrapping_add(1), (val >> 8) as u8);
        self.write(addr, val as u8);
    }
    fn if_(&self) -> u8;
    /// CPU が `bit` の割り込みを受け付けた。IF に見えるだけで、まだ受け付けられない要求も消える。
    fn acknowledge_irq(&mut self, bit: u8);
    /// [`Self::acknowledge_irq`] の次の M-cycle。
    fn finish_acknowledging_irq(&mut self, bit: u8);
    fn ie(&self) -> u8;
    /// 速度の切り替えが準備されているか（KEY1 bit0）。
    fn speed_switch_requested(&self) -> bool;
    /// STOP 命令によるダブルスピード切替。bit7（速度フラグ）は通常の write() 経由では
    /// 変更できない内部状態のため、専用メソッドとして公開する。
    fn perform_speed_switch(&mut self);
    /// CPU が HALT に入った。
    fn on_halt(&mut self);
    /// CPU が HALT から復帰した。
    fn on_unhalt(&mut self);
}

/// 0xFF00..=0xFFFF の各番地に 1bit を割り当てた集合を作る。
const fn io_set(ranges: &[(u8, u8)]) -> [u32; 8] {
    let mut set = [0u32; 8];
    let mut i = 0;
    while i < ranges.len() {
        let mut r = ranges[i].0 as usize;
        while r <= ranges[i].1 as usize {
            set[r >> 5] |= 1 << (r & 31);
            r += 1;
        }
        i += 1;
    }
    set
}

#[inline(always)]
fn io_bit(set: &[u32; 8], addr: u16) -> bool {
    let r = (addr & 0xFF) as usize;
    set[r >> 5] >> (r & 31) & 1 != 0
}

/// 次の Timer / Serial / OAM DMA / PPU イベントまで値が変わらない I/O レジスタ。
/// CGB のパレット RAM (0x69, 0x6B) は [`Mmu::read_stable_slow`] で個別判定する。
/// SB (0x01) は転送中に 1 bit ずつ、DIV/TIMA (0x04–0x05) と APU (0x10–0x3F) はサイクルごとに進むため含めない。
static IO_READ_STABLE: [u32; 8] = io_set(&[
    (0x00, 0x00), // P1（ボタン状態はフレーム完成時にしか更新されない）
    (0x02, 0x02), // SC
    (0x0F, 0x0F), // IF
    (0x40, 0x4B), // PPU レジスタ
    (0x4D, 0x4D), // KEY1
    (0x4F, 0x4F), // VBK
    (0x51, 0x55), // HDMA
    (0x68, 0x6C), // CGB パレット / OPRI
    (0x70, 0x70), // SVBK
    (0xFF, 0xFF), // IE
]);

/// 書き込んでも次の Timer / Serial / OAM DMA / PPU イベントの時刻・割り込み要求が変わらない I/O レジスタ。
/// - SB (0x01) は、転送中に書くと、そのとき何 bit ずれていたかで後の値が変わるため含めない。
/// - LCDC (0x40)・STAT (0x41)・LYC (0x45)・CGB のパレット RAM (0x69, 0x6B) は値や時刻次第なので [`Mmu::write_stable_slow`] で個別判定する。
/// - HDMA5 (0x55) は HBlank DMA の開始で `run_fast` の境界またぎ可否が変わるため含めない。
/// - OAM DMA (0x46) は書き込みが次のイベントの時刻を決めるため含めない。
/// - IF / IE は書き込み直後に割り込みが成立しうるため含めない。
static IO_WRITE_STABLE: [u32; 8] = io_set(&[
    (0x00, 0x00), // P1
    (0x42, 0x43), // SCY / SCX
    (0x47, 0x4B), // DMG パレット / WY / WX
    (0x4D, 0x4D), // KEY1（速度が変わるのは STOP 実行時）
    (0x4F, 0x4F), // VBK
    (0x51, 0x54), // HDMA 転送元・先
    (0x68, 0x6C), // CGB パレット / OPRI
    (0x70, 0x70), // SVBK
]);

/// CPU が HALT 中か。HBlank DMA の停止と再開に使う。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Halt {
    No,
    /// HBlank 中で、HBlank DMA の始まる時刻を過ぎてから HALT に入った
    InHblank,
    /// それ以外の時刻に HALT に入った
    OutsideHblank,
}

/// フィールド順は意図的: ARM のロード/ストア即値オフセットは 4KB までしか届かないため、
/// 毎命令触れる小さなフィールドを先頭に集め、大きな配列を持つ `wram` / `ppu` を末尾に置く。
/// 既定の `repr(Rust)` では並びが保証されず、97KB 先への `movw/movt` が各所に展開される。
#[repr(C)]
pub struct Mmu<C: CartridgeBus> {
    pub timer: Timer,
    pub serial: Serial,
    pub oam_dma: OamDma,
    /// 割り込みフラグ (0xFF0F)
    pub if_: u8,
    /// 割り込み許可 (0xFFFF)
    pub ie: u8,
    /// CGB モードで動作しているか
    pub cgb_mode: bool,
    /// KEY1 (0xFF4D): bit7=現在の速度(0=通常, 1=倍速), bit0=切替準備
    key1: u8,
    /// HDMA 転送元アドレス (HDMA1/2)
    hdma_src: u16,
    /// HDMA 転送先アドレス (HDMA3/4, 常に 0x8000-0x9FFF 内)
    hdma_dst: u16,
    /// 残り転送ブロック数（1 ブロック = 16 バイト）。0 = 転送なし
    hdma_remaining: u8,
    /// true = HBlank DMA、false = 汎用 DMA（汎用は即座に完了するので状態は不要）
    hdma_hblank_mode: bool,
    /// HDMA が CPU を止める残り CPU M-cycle 数。転送自体は開始時に済ませ、時間だけを後から進める
    pub hdma_stall: u32,
    /// HBlank DMA の 1 ブロックが要求されていて、CPU が止まるのを待っているか
    hblank_dma_requested: bool,
    /// 要求と同時に CPU が割り込みを受け付けられたので、HBlank DMA の転送をその後に回すか
    pub hblank_dma_yields: bool,
    /// CPU の HALT 状態
    halt: Halt,
    pub joypad: Joypad,
    pub cart: C,
    pub hram: HRam,
    pub bootrom: Bootrom,
    pub apu: Apu,
    pub wram: WRam,
    pub ppu: Ppu,
    /// blargg テスト ROM の出力監視（host のみ）
    #[cfg(feature = "test-harness")]
    pub test: TestHarness,
}

impl<C: CartridgeBus> Mmu<C> {
    pub fn new(bootrom: Bootrom, cart: C) -> Self {
        Self {
            bootrom,
            cart,
            wram: WRam::new(),
            hram: HRam::new(),
            ppu: Ppu::new(),
            timer: Timer::new(),
            serial: Serial::new(),
            oam_dma: OamDma::new(),
            joypad: Joypad::new(),
            apu: Apu::new(),
            cgb_mode: false,
            key1: 0,
            hdma_src: 0,
            hdma_dst: 0,
            hdma_remaining: 0,
            hdma_hblank_mode: false,
            hdma_stall: 0,
            hblank_dma_requested: false,
            hblank_dma_yields: false,
            halt: Halt::No,
            if_: 0,
            ie: 0,
            #[cfg(feature = "test-harness")]
            test: TestHarness::new(),
        }
    }

    /// スタック上に約 96KB の一時コピーを作らず、`dst` を直接初期化する。
    ///
    /// # Safety
    /// `dst` はアラインされた書き込み可能な `Mmu<C>` 領域を指していること。
    pub unsafe fn init_in_place(dst: *mut Self, bootrom: Bootrom, cart: C) {
        unsafe {
            core::ptr::addr_of_mut!((*dst).bootrom).write(bootrom);
            core::ptr::addr_of_mut!((*dst).cart).write(cart);
            WRam::init_in_place(core::ptr::addr_of_mut!((*dst).wram));
            core::ptr::addr_of_mut!((*dst).hram).write(HRam::new());
            Ppu::init_in_place(core::ptr::addr_of_mut!((*dst).ppu));
            core::ptr::addr_of_mut!((*dst).timer).write(Timer::new());
            core::ptr::addr_of_mut!((*dst).joypad).write(Joypad::new());
            core::ptr::addr_of_mut!((*dst).apu).write(Apu::new());
            core::ptr::addr_of_mut!((*dst).cgb_mode).write(false);
            core::ptr::addr_of_mut!((*dst).key1).write(0);
            core::ptr::addr_of_mut!((*dst).hdma_src).write(0);
            core::ptr::addr_of_mut!((*dst).hdma_dst).write(0);
            core::ptr::addr_of_mut!((*dst).hdma_remaining).write(0);
            core::ptr::addr_of_mut!((*dst).hdma_hblank_mode).write(false);
            core::ptr::addr_of_mut!((*dst).hdma_stall).write(0);
            core::ptr::addr_of_mut!((*dst).hblank_dma_requested).write(false);
            core::ptr::addr_of_mut!((*dst).hblank_dma_yields).write(false);
            core::ptr::addr_of_mut!((*dst).halt).write(Halt::No);
            core::ptr::addr_of_mut!((*dst).if_).write(0);
            core::ptr::addr_of_mut!((*dst).ie).write(0);
            core::ptr::addr_of_mut!((*dst).serial).write(Serial::new());
            core::ptr::addr_of_mut!((*dst).oam_dma).write(OamDma::new());
            #[cfg(feature = "test-harness")]
            core::ptr::addr_of_mut!((*dst).test).write(TestHarness::new());
        }
    }

    /// カートリッジヘッダを読んで CGB モードを確定し、Ppu にも伝播する
    pub fn set_cgb_mode(&mut self, cgb_mode: bool) {
        self.cgb_mode = cgb_mode;
        self.ppu.cgb_mode = cgb_mode;
        self.apu.cgb_mode = cgb_mode;
        if cgb_mode {
            // KEY1 初期値: 通常速度・切替準備なし
            self.key1 = 0x00;
        }
    }

    /// 現在ダブルスピードで動作しているか（KEY1 bit7）
    pub fn double_speed(&self) -> bool {
        self.key1 & 0x80 != 0
    }

    /// 速度の切り替えが準備されているか（KEY1 bit0）
    fn speed_switch_requested(&self) -> bool {
        self.key1 & 0x01 != 0
    }

    /// DIV を 0 に戻す。同じカウンタで動くタイマー・シリアル・APU Frame Sequencer も進むことがある。
    fn reset_div(&mut self, div_apu_ds: bool) {
        let div_apu_falling = self.timer.div_apu_bit(div_apu_ds);
        self.serial.on_div_reset(self.timer.counter());
        self.timer.write(0xFF04, 0);
        if div_apu_falling {
            self.apu.clock_frame_sequencer();
        }
    }

    /// STOP 命令によるダブルスピード切替を実行する。STOP は DIV もリセットする。
    fn perform_speed_switch(&mut self) {
        let old_ds = self.double_speed();
        self.key1 = (self.key1 ^ 0x80) & !0x01;
        self.ppu.set_double_speed(self.key1 & 0x80 != 0);
        self.reset_div(old_ds);
    }

    fn on_halt(&mut self) {
        let hblank_dma_started = self.ppu.in_hblank() && !self.ppu.hblank_dma_is_scheduled();
        self.halt = if hblank_dma_started { Halt::InHblank } else { Halt::OutsideHblank };
        self.oam_dma.on_halt();
    }

    /// HALT 中に HBlank に入り、まだ HBlank にいれば、止めていた HBlank DMA を 1 ブロック送る。
    /// 割り込みで復帰するときも、PC をスタックに積む前に送る（gambatte の `hdma_vs_m0` による推定）。
    fn on_unhalt(&mut self) {
        let entered_hblank = self.halt == Halt::OutsideHblank && self.ppu.in_hblank();
        self.halt = Halt::No;
        self.oam_dma.on_unhalt();
        if entered_hblank {
            self.request_hblank_dma();
            self.run_requested_hblank_dma();
        }
    }

    /// HBlank DMA が進行中か（境界またぎの可否判定に使用）。
    #[inline(always)]
    pub fn has_pending_hblank_dma(&self) -> bool {
        self.hdma_hblank_mode && self.hdma_remaining > 0
    }

    /// 要求済みか進行中の HBlank DMA の転送元が I/O レジスタ域か。
    #[inline(always)]
    pub fn hblank_dma_reads_io(&self) -> bool {
        (self.hblank_dma_requested || self.has_pending_hblank_dma()) && self.hdma_src >= 0xFF00
    }

    /// 実カートリッジの先行アドレス発行（プリフェッチ）を解除する。
    #[inline(always)]
    pub fn cancel_cart_prefetch(&self) {
        self.cart.cancel_prefetch();
    }

    /// OAM DMA を `n` M-cycle 進める。CPU が同じ M-cycle に行うアクセスより後、PPU を進める前に呼ぶ。
    /// `ppu_half_cycles` は、PPU が最後に進んでから `n` M-cycle 後までの長さ（通常速度の 0.5 M-cycle 単位）。
    #[inline(always)]
    pub fn advance_oam_dma(&mut self, n: u32, ppu_half_cycles: u32) {
        if self.oam_dma.is_busy() {
            self.run_oam_dma(n, ppu_half_cycles);
        }
    }

    #[inline(never)]
    fn run_oam_dma(&mut self, mut cycles: u32, ppu_half_cycles: u32) {
        while cycles > 0 {
            let source = self.oam_dma.source();
            let was_transferring = self.oam_dma.is_transferring();
            let (n, mut positions) = self.oam_dma.advance(cycles);
            if self.oam_dma.is_transferring() != was_transferring {
                self.ppu.set_oam_dma_transferring(!was_transferring, ppu_half_cycles);
            }
            cycles -= n;
            // 競合は 1 M-cycle ずつ進めているときにだけ起こる
            if let Some(val) = self.oam_dma.take_replaced() {
                self.ppu.oam_dma_write(positions.start, &[val]);
                positions.start += 1;
            }
            if positions.is_empty() {
                continue;
            }
            if let 0xC000..=0xDFFF = source {
                let bytes = self.wram.oam_dma_slice(source & 0xFF00);
                let range = positions.start as usize..positions.end as usize;
                self.ppu.oam_dma_write(positions.start, &bytes[range]);
            } else {
                for position in positions {
                    let val = self.read_oam_dma_source(source & 0xFF00 | position as u16);
                    self.ppu.oam_dma_write(position, &[val]);
                }
            }
        }
    }

    /// OAM DMA が `addr` から読む値。
    fn read_oam_dma_source(&self, addr: u16) -> u8 {
        match addr {
            0x8000..=0x9FFF => self.ppu.oam_dma_read_vram(addr),
            // OAM や I/O は見えず、DMG では WRAM のエコーが続く。CGB では WRAM につながらない
            0xE000.. if self.cgb_mode => 0xFF,
            0xE000.. => self.wram.read(addr),
            _ => self.read_without_conflict(addr),
        }
    }

    /// `addr` への CPU のアクセスが、転送中の OAM DMA と同じバスを使うか。
    ///
    /// DMG のバスは VRAM とそれ以外の 2 つ、CGB ではさらに WRAM が分かれている。OAM と 0xFF00 以降は CPU の内部にある。
    /// CGB で 0xE000 以上を転送元にしたときは、カートリッジのバスを使う（gambatte の `oamdma` から推定）。
    fn conflicts_with_oam_dma(&self, addr: u16) -> bool {
        #[derive(PartialEq)]
        enum Bus {
            Cartridge,
            Vram,
            Wram,
        }
        let bus = |addr, wram_end| match addr {
            0x8000..=0x9FFF => Bus::Vram,
            0xC000.. if self.cgb_mode && addr < wram_end => Bus::Wram,
            _ => Bus::Cartridge,
        };
        addr < 0xFE00 && bus(addr, 0xFE00) == bus(self.oam_dma.source(), 0xE000)
    }

    /// CGB でカートリッジのバスから転送している間は、CPU から見える WRAM の番地の bit 12 が転送元のものになる
    /// （gambatte の `oamdma` から推定）。
    fn wram_addr_during_oam_dma(&self, addr: u16) -> u16 {
        let source = self.oam_dma.source();
        let from_cartridge = !(0x8000..0xA000).contains(&source) && !(0xC000..0xE000).contains(&source);
        if self.cgb_mode && from_cartridge && (0xC000..0xFE00).contains(&addr) {
            0xC000 | source & 0x1000 | addr & 0x0FFF
        } else {
            addr
        }
    }

    #[cold]
    #[inline(never)]
    fn read_during_oam_dma(&self, addr: u16) -> u8 {
        if !self.conflicts_with_oam_dma(addr) {
            return self.read_without_conflict(self.wram_addr_during_oam_dma(addr));
        }
        let source = self.oam_dma.source();
        if self.cgb_mode && (0x8000..0xA000).contains(&source) {
            // 書かれる値は gambatte の `oamdma` から推定
            self.oam_dma.replace_byte(0);
        }
        self.read_oam_dma_source(source)
    }

    /// 競合した書き込みは本来の番地に届かず、代わりに OAM へ書かれる値が変わる（gambatte の `oamdma` から推定）。
    #[cold]
    #[inline(never)]
    fn write_during_oam_dma(&mut self, addr: u16, val: u8) {
        let source = self.oam_dma.source();
        if !self.conflicts_with_oam_dma(addr) {
            if (0xFF00..0xFF80).contains(&addr) {
                // この M-cycle のバイトは、書き込みでバンクや転送元が変わる前に読み終えている
                self.oam_dma.replace_byte(self.read_oam_dma_source(source));
            }
            self.write_without_conflict(self.wram_addr_during_oam_dma(addr), val);
            return;
        }
        match source {
            0x8000..=0x9FFF if self.cgb_mode => self.oam_dma.replace_byte(0),
            0xC000..=0xDFFF if self.cgb_mode => {}
            // CPU と WRAM の両方がデータバスを駆動する
            0xC000.. if !self.cgb_mode => {
                self.oam_dma.replace_byte(val & self.read_oam_dma_source(source));
            }
            _ => self.oam_dma.replace_byte(val),
        }
    }

    /// HDMA の 1 ブロック (16 バイト) を VRAM オフセット `dst` へ転送する。`src` / `dst` は 16 バイト境界。
    fn copy_hdma_block(&mut self, src: u16, dst: u16) {
        let Some(vram) = self.ppu.vram_block_mut(dst) else {
            return;
        };
        match src {
            0x0100..=0x7FFF => {
                for (i, byte) in vram.iter_mut().enumerate() {
                    *byte = self.cart.read_rom(src + i as u16);
                }
            }
            0xC000..=0xFDFF => *vram = *self.wram.block(src),
            _ => {
                let block: [u8; 16] = core::array::from_fn(|i| self.read_without_conflict(src + i as u16));
                if let Some(vram) = self.ppu.vram_block_mut(dst) {
                    *vram = block;
                }
            }
        }
    }

    /// `blocks` ブロックの転送にかかる間、CPU を止める。1 ブロックは速度によらず通常速度の 8 M-cycle。
    /// そのほかに、転送 1 回につき CPU の 2 M-cycle がかかる（gambatte の `gdma_cycles` と `hdma_cycles` による推定）。
    fn stall_for_hdma(&mut self, blocks: u32) {
        self.hdma_stall += blocks * if self.double_speed() { 16 } else { 8 } + 2;
    }

    /// [`Ppu::hblank_trigger`] が立ったときに呼ぶ。HBlank DMA が進行中なら、始まる時刻に 1 ブロックの転送を要求する。
    /// `ie` は、この M-cycle に CPU が書く前の IE（IME=0 なら 0）。その割り込みをもう受け付けられるなら、転送より先になる
    /// （gambatte の `irq_precedence` にある `hdma_vs_m0` と `late_hdma_vs` による推定）。
    pub fn on_hblank_trigger(&mut self, ie: u8) {
        if !self.ppu.take_hblank_dma_due() {
            if !self.has_pending_hblank_dma() || self.halt != Halt::No {
                return;
            }
            if self.ppu.delays_hblank_dma() {
                return self.ppu.schedule_hblank_dma();
            }
        }
        self.start_hblank_dma_block();
        self.hblank_dma_yields = self.hblank_dma_requested && ie & self.if_ & 0x1F != 0;
    }

    /// HBlank DMA が進行中なら、1 ブロックの転送を要求する。
    fn request_hblank_dma(&mut self) {
        if self.has_pending_hblank_dma() {
            self.start_hblank_dma_block();
        }
    }

    /// HBlank DMA の 1 ブロックの転送を要求する。CPU の HALT 中は要求しない。
    /// CPU が今の命令を終えて止まるまでの書き込みは、このブロックの転送に間に合う（gambatte の `hdma_late` による推定）。
    fn start_hblank_dma_block(&mut self) {
        if self.halt == Halt::No && !self.hblank_dma_requested {
            self.hblank_dma_requested = true;
            self.stall_for_hdma(1);
        }
    }

    /// 要求されていれば、HBlank DMA の 1 ブロックを送る。HDMA のために CPU が止まっている間に呼ぶ。
    #[inline(always)]
    pub fn run_requested_hblank_dma(&mut self) {
        if !core::mem::take(&mut self.hblank_dma_requested) {
            return;
        }
        self.hblank_dma_yields = false;
        self.copy_hdma_block(self.hdma_src, self.hdma_dst);
        self.hdma_src = self.hdma_src.wrapping_add(16);
        self.hdma_dst = (self.hdma_dst.wrapping_add(16)) & 0x1FF0;
        self.hdma_remaining = self.hdma_remaining.saturating_sub(1);
        if self.hdma_remaining == 0 {
            self.hdma_hblank_mode = false;
        }
    }

    /// BootROM をスキップして CGB 起動直後のハードウェアレジスタ値をセットする
    pub fn apply_cgb_init(&mut self) {
        // PPU（DMG と同じ初期値）
        self.write(0xFF40, 0x91); // LCDC
        self.write(0xFF41, 0x85); // STAT
        self.write(0xFF47, 0xFC); // BGP（DMG 互換パレット）
        self.write(0xFF48, 0xFF); // OBP0
        self.write(0xFF49, 0xFF); // OBP1
        // CGB 追加レジスタ
        self.key1 = 0x00; // KEY1: 通常速度・切替準備なし
        self.write(0xFF4F, 0x00); // VBK: VRAM バンク 0
        self.write(0xFF70, 0x01); // SVBK: WRAM バンク 1
        self.ppu.set_boot_position(144, 73);
        // タイマー
        self.timer.set_counter(0x7A8); // DIV = 0x1E。位相は gambatte の div テストに合わせた
        self.write(0xFF05, 0x00);
        self.write(0xFF06, 0x00);
        self.write(0xFF07, 0x00);
        // APU
        self.apu.apply_boot_state(true);
        // 割り込み
        self.if_ = 0xE1;
        self.ie = 0x00;
    }

    /// BootROM をスキップして DMG 起動直後のハードウェアレジスタ値をセットする
    pub fn apply_dmg_init(&mut self) {
        // PPU
        self.write(0xFF40, 0x91); // LCDC
        self.write(0xFF41, 0x85); // STAT
        self.write(0xFF47, 0xFC); // BGP
        self.write(0xFF48, 0xFF); // OBP0
        self.write(0xFF49, 0xFF); // OBP1
        self.ppu.set_boot_position(0, 15);
        // タイマー
        self.timer.set_counter(0x2AF3); // DIV = 0xAB。位相は mooneye の boot_div に合わせた
        self.write(0xFF05, 0x00); // TIMA
        self.write(0xFF06, 0x00); // TMA
        self.write(0xFF07, 0x00); // TAC
        // APU
        self.apu.apply_boot_state(false);
        // 割り込み
        self.if_ = 0xE1;
        self.ie = 0x00;
    }

    /// ボタン状態を更新し、新たに押下があれば Joypad 割り込みフラグをセットする
    pub fn update_joypad(&mut self, state: &ButtonState) {
        if self.joypad.update(state) {
            self.if_ |= 0x10; // Joypad 割り込み
        }
    }

    /// CPU から見た読み出し。
    #[inline(always)]
    pub fn read(&self, addr: u16) -> u8 {
        if self.oam_dma.is_transferring() {
            return self.read_during_oam_dma(addr);
        }
        self.read_without_conflict(addr)
    }

    #[inline(always)]
    fn read_without_conflict(&self, addr: u16) -> u8 {
        if addr < 0x8000 {
            if addr >= 0x0100 || !self.bootrom.is_active() {
                return self.cart.read_rom(addr);
            }
            return self.bootrom.read(addr);
        }
        if addr.wrapping_sub(0xC000) < 0x3E00 {
            return self.wram.read(addr);
        }
        if addr.wrapping_sub(0xFF80) < 0x7F {
            return self.hram.read(addr);
        }
        self.read_slow(addr)
    }

    #[cold]
    #[inline(never)]
    fn read_slow(&self, addr: u16) -> u8 {
        match addr {
            0xA000..=0xBFFF => self.cart.read(addr),
            0xFE00..=0xFEFF if self.oam_dma.is_transferring() => 0xFF,
            0x8000..=0x9FFF | 0xFE00..=0xFEFF => self.ppu.read(addr),
            0xFF00 => self.joypad.read(),
            0xFF01 | 0xFF02 => self.serial.read(addr, self.cgb_mode),
            0xFF04..=0xFF07 => self.timer.read(addr),
            0xFF0F => {
                let timer = (self.timer.irq_visible() as u8) << 2;
                let serial = (self.serial.irq_visible() as u8) << 3;
                self.if_ | self.ppu.irqs_visible_early() | timer | serial | 0xE0 // 上位3bitは常に1
            }
            0xFF10..=0xFF3F => self.apu.read(addr),
            0xFF46 => self.oam_dma.page(),
            // CGB 専用レジスタは DMG には存在しない
            0xFF4C..=0xFF7F if !self.cgb_mode => 0xFF,
            0xFF40..=0xFF4B | 0xFF4F | 0xFF68..=0xFF6C => self.ppu.read(addr),
            0xFF4D => self.key1 | 0x7E, // 未使用ビットは 1
            // HDMA: ソース/デスティネーションは書き込みのみ、読み出しは 0xFF
            0xFF51..=0xFF54 => 0xFF,
            0xFF55 => {
                // bit7=0: 転送中、bits 0-6: 残りブロック数-1。
                // 途中で止めると bit7=1 で止めたときに書いた値が、完了後は 0xFF が見える
                let idle = if self.hdma_hblank_mode { 0 } else { 0x80 };
                idle | (self.hdma_remaining.wrapping_sub(1) & 0x7F)
            }
            0xFF70 => self.wram.read_svbk(),
            0xFF50 => 0xFF,
            0xFFFF => self.ie,
            _ => 0xFF,
        }
    }

    #[inline(never)]
    fn read_stable_slow(&self, addr: u16) -> Option<u8> {
        if (0x8000..0xA000).contains(&addr) {
            return Some(self.ppu.read_vram(addr));
        }
        if addr >= 0xFF00 {
            let stable = match addr {
                0xFF69 | 0xFF6B => self.ppu.palette_ram_lock_is_stable(),
                _ => io_bit(&IO_READ_STABLE, addr),
            };
            if !stable {
                return None;
            }
        }
        Some(self.read_without_conflict(addr))
    }

    #[inline(never)]
    fn write_stable_slow(&mut self, addr: u16, val: u8) -> bool {
        if (0x8000..0xA000).contains(&addr) {
            self.ppu.write_vram(addr, val);
            return true;
        }
        if addr >= 0xFF00 {
            if self.ppu.write_splits_line(addr, val) || self.ppu.write_controls_window(addr, val) {
                return false;
            }
            let stable = match addr {
                // LCDC は LCD の ON/OFF が変わらない限り、次の描画で参照されるだけ
                0xFF40 => (self.ppu.lcdc() ^ val) & 0x80 == 0,
                0xFF41 => !self.ppu.stat_write_affects_events(val),
                0xFF45 => self.ppu.lyc_write_is_stable(val),
                0xFF69 | 0xFF6B => self.ppu.palette_ram_lock_is_stable(),
                _ => io_bit(&IO_WRITE_STABLE, addr),
            };
            if !stable {
                return false;
            }
        }
        self.write_without_conflict(addr, val);
        true
    }

    /// CPU からの書き込み。
    #[inline(always)]
    pub fn write(&mut self, addr: u16, val: u8) {
        if self.oam_dma.is_transferring() {
            self.write_during_oam_dma(addr, val);
            return;
        }
        self.write_without_conflict(addr, val);
    }

    #[inline(always)]
    fn write_without_conflict(&mut self, addr: u16, val: u8) {
        if addr.wrapping_sub(0xC000) < 0x3E00 {
            self.wram.write(addr, val);
            return;
        }
        if addr.wrapping_sub(0xFF80) < 0x7F {
            self.hram.write(addr, val);
            return;
        }
        self.write_slow(addr, val);
    }

    #[cold]
    #[inline(never)]
    fn write_slow(&mut self, addr: u16, val: u8) {
        match addr {
            0x0000..=0x7FFF | 0xA000..=0xBFFF => {
                self.cart.write(addr, val);
                #[cfg(feature = "test-harness")]
                self.test.on_cart_write(addr, val);
            }
            0x8000..=0x9FFF => self.ppu.write(addr, val),
            0xFE00..=0xFEFF if self.oam_dma.is_transferring() => {}
            0xFE00..=0xFEFF => self.ppu.write(addr, val),
            0xFF00 => self.joypad.write(val),
            0xFF01 => self.serial.write_data(val),
            0xFF02 => {
                #[cfg(feature = "test-harness")]
                if val & 0x80 != 0 {
                    self.test.on_serial(self.serial.read(0xFF01, self.cgb_mode));
                }
                self.serial.write_control(val, self.cgb_mode, self.timer.counter());
            }
            0xFF04 => self.reset_div(self.double_speed()),
            0xFF05..=0xFF07 => self.timer.write(addr, val),
            0xFF0F => {
                self.if_ = val & 0x1F;
                self.ppu.on_if_write(0xFF);
                self.timer.on_if_write();
                self.serial.on_if_write();
            }
            0xFF26 => {
                // CPU の書き込みは M-cycle 後半で起きるため、この M-cycle 終了時の DIV-APU ビットを参照する
                let div_apu_high =
                    (self.timer.counter().wrapping_add(1) >> (10 + self.double_speed() as u32)) & 1
                        != 0;
                self.apu.write_nr52(val, div_apu_high);
            }
            0xFF10..=0xFF3F => {
                let ds = self.double_speed() as u32;
                let period_mask = (2048u32 << ds) - 1;
                let rem_to_edge = period_mask - (self.timer.counter() & period_mask);
                let div_apu_edge = rem_to_edge == 0;
                let div_apu_edge_next = rem_to_edge > 0 && rem_to_edge <= (1u32 << ds);
                self.apu.write_with_div_edge(addr, val, div_apu_edge, div_apu_edge_next);
            }
            0xFF46 => self.oam_dma.start(val),
            0xFF40..=0xFF4B | 0xFF4F | 0xFF68..=0xFF6C => {
                self.ppu.write(addr, val);
                // LCDC / STAT / LYC への書き込みは、その場で STAT 割り込みを起こしうる
                if self.ppu.stat_irq {
                    self.ppu.stat_irq = false;
                    self.if_ |= 0x02;
                }
            }
            0xFF4D => {
                if self.cgb_mode {
                    self.key1 = (self.key1 & 0x80) | (val & 0x01);
                }
            }
            0xFF51 => self.hdma_src = (self.hdma_src & 0x00FF) | ((val as u16) << 8),
            0xFF52 => self.hdma_src = (self.hdma_src & 0xFF00) | (val as u16 & 0xF0),
            0xFF53 => self.hdma_dst = (self.hdma_dst & 0x00FF) | (((val & 0x1F) as u16) << 8),
            0xFF54 => self.hdma_dst = (self.hdma_dst & 0xFF00) | (val as u16 & 0xF0),
            0xFF55 => {
                if self.cgb_mode {
                    if val & 0x80 == 0 && self.has_pending_hblank_dma() {
                        // 進行中の HBlank DMA を止めるだけで、転送はしない。要求済みのブロックは送られる
                        self.hdma_hblank_mode = false;
                        self.hdma_remaining = (val & 0x7F) + 1;
                    } else if val & 0x80 == 0 {
                        // 汎用 DMA: 全ブロックを即時転送
                        let blocks = (val & 0x7F) as u16 + 1;
                        for b in 0..blocks {
                            self.copy_hdma_block(
                                self.hdma_src.wrapping_add(b * 16),
                                self.hdma_dst + b * 16,
                            );
                        }
                        self.hdma_src = self.hdma_src.wrapping_add(blocks * 16);
                        self.hdma_dst = (self.hdma_dst.wrapping_add(blocks * 16)) & 0x1FF0;
                        self.hdma_remaining = 0;
                        self.stall_for_hdma(blocks as u32);
                    } else {
                        // HBlank DMA: 16 バイト/HBlank ずつ転送
                        self.hdma_remaining = (val & 0x7F) + 1;
                        self.hdma_hblank_mode = true;
                        // HBlank 中（LCD OFF を含む）に始めると、次の HBlank を待たず最初の 1 ブロックを送る
                        if self.ppu.in_hblank() {
                            self.request_hblank_dma();
                        }
                    }
                }
            }
            0xFF70 if self.cgb_mode => self.wram.write_svbk(val),
            0xFF50 => self.bootrom.write(addr, val),
            0xFFFF => self.ie = val,
            _ => {}
        }
    }
}

/// blargg テスト ROM のシリアル/外部RAM出力を監視するハーネス（host 専用）。
///
/// 標準出力は行わず、出力バイトを `serial_log` / `ram_text_buf` に蓄積し、
/// "Passed"/"Failed" 検出または外部RAMシグネチャで `test_done` を立てる。
/// host 側はこれらのバッファを読んで標準出力へ流す。
#[cfg(feature = "test-harness")]
pub struct TestHarness {
    /// シリアル(0xFF01/0xFF02)経由の出力ログ
    pub serial_log: heapless::Vec<u8, 8192>,
    /// 外部RAM経由(blargg v2)のテキスト出力
    pub ram_text_buf: heapless::Vec<u8, 8192>,
    /// テスト完了フラグ
    pub test_done: bool,
    /// 外部RAM監視バッファ ($A000-$A003)
    ram_monitor: [u8; 4],
    ram_sig_ok: bool,
}

#[cfg(feature = "test-harness")]
impl TestHarness {
    fn new() -> Self {
        Self {
            serial_log: heapless::Vec::new(),
            ram_text_buf: heapless::Vec::new(),
            test_done: false,
            ram_monitor: [0x80, 0, 0, 0],
            ram_sig_ok: false,
        }
    }

    fn on_serial(&mut self, byte: u8) {
        let _ = self.serial_log.push(byte);
        // blargg テストは "Passed" または "Failed" で終了
        if slice_ends_with(&self.serial_log, b"Passed")
            || slice_ends_with(&self.serial_log, b"Failed")
        {
            self.test_done = true;
        }
    }

    fn on_cart_write(&mut self, addr: u16, val: u8) {
        // blargg v2テスト: 外部RAMへの結果書き込みを監視
        if (0xA000..=0xA003).contains(&addr) {
            self.ram_monitor[(addr - 0xA000) as usize] = val;
            // シグネチャ確認: $A001=$DE, $A002=$B0, $A003=$61
            if self.ram_monitor[1] == 0xDE
                && self.ram_monitor[2] == 0xB0
                && self.ram_monitor[3] == 0x61
            {
                self.ram_sig_ok = true;
            }
            // $A000 != 0x80 かつシグネチャあり = テスト完了
            if self.ram_sig_ok && addr == 0xA000 && val != 0x80 {
                self.test_done = true;
            }
        } else if (0xA004..0xB000).contains(&addr) && val != 0 {
            // テキスト出力バッファに追記
            let _ = self.ram_text_buf.push(val);
        }
    }
}

#[cfg(feature = "test-harness")]
fn slice_ends_with(buf: &[u8], pat: &[u8]) -> bool {
    buf.len() >= pat.len() && &buf[buf.len() - pat.len()..] == pat
}

impl<C: CartridgeBus> MemoryBus for Mmu<C> {
    #[inline(always)]
    fn read(&self, addr: u16) -> u8 {
        Mmu::read(self, addr)
    }
    #[inline(always)]
    fn write(&mut self, addr: u16, val: u8) {
        Mmu::write(self, addr, val)
    }
    #[inline(always)]
    fn read_without_conflict(&self, addr: u16) -> u8 {
        Mmu::read_without_conflict(self, addr)
    }
    #[inline(always)]
    fn write_without_conflict(&mut self, addr: u16, val: u8) {
        Mmu::write_without_conflict(self, addr, val)
    }
    #[inline(always)]
    fn read_hram(&self, offset: u8) -> u8 {
        self.hram.read(offset as u16)
    }
    #[inline(always)]
    fn write_hram(&mut self, offset: u8, val: u8) {
        self.hram.write(offset as u16, val);
    }
    #[inline(always)]
    fn bootrom_active(&self) -> bool {
        self.bootrom.is_active()
    }
    #[inline(always)]
    fn read_rom(&self, addr: u16) -> u8 {
        self.cart.read_rom(addr)
    }
    #[inline(always)]
    fn read_stable(&self, addr: u16) -> Option<u8> {
        if (0x0100..0x8000).contains(&addr) {
            return Some(self.cart.read_rom(addr));
        }
        if addr.wrapping_sub(0xC000) < 0x3E00 {
            return Some(self.wram.read(addr));
        }
        if addr.wrapping_sub(0xFF80) < 0x7F {
            return Some(self.hram.read(addr));
        }
        self.read_stable_slow(addr)
    }
    #[inline(always)]
    fn write_stable(&mut self, addr: u16, val: u8) -> bool {
        if addr.wrapping_sub(0xC000) < 0x3E00 {
            self.wram.write(addr, val);
            return true;
        }
        if addr.wrapping_sub(0xFF80) < 0x7F {
            self.hram.write(addr, val);
            return true;
        }
        self.write_stable_slow(addr, val)
    }
    #[inline(always)]
    fn read_wram16(&self, addr: u16) -> u16 {
        self.wram.read16(addr)
    }
    #[inline(always)]
    fn write_wram16(&mut self, addr: u16, val: u16) {
        self.wram.write16(addr, val);
    }
    #[inline(always)]
    fn if_(&self) -> u8 {
        self.if_
    }
    #[inline(always)]
    fn acknowledge_irq(&mut self, bit: u8) {
        self.if_ &= !(1 << bit);
        match bit {
            0 | 1 => self.ppu.on_if_write(1 << bit),
            2 => self.timer.on_if_write(),
            3 => self.serial.on_if_write(),
            _ => {}
        }
    }
    /// CGB では、タイマーとシリアルの要求がもう 1 M-cycle 消え続ける（gambatte の
    /// `tc00_irq_late_retrigger` と `start_wait_trigger_int8_read_if` による推定）。
    fn finish_acknowledging_irq(&mut self, bit: u8) {
        match bit {
            0 | 1 => self.ppu.finish_acknowledging_irq(1 << bit),
            2 | 3 if self.cgb_mode => self.acknowledge_irq(bit),
            _ => {}
        }
    }
    #[inline(always)]
    fn ie(&self) -> u8 {
        self.ie
    }
    #[inline(always)]
    fn speed_switch_requested(&self) -> bool {
        Mmu::speed_switch_requested(self)
    }
    #[inline(always)]
    fn perform_speed_switch(&mut self) {
        Mmu::perform_speed_switch(self)
    }
    #[inline(always)]
    fn on_halt(&mut self) {
        Mmu::on_halt(self)
    }
    #[inline(always)]
    fn on_unhalt(&mut self) {
        Mmu::on_unhalt(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::NullCartridge;

    /// WRAM 0xC000 から VRAM 0x8000 への転送を設定した CGB。
    fn cgb_with_hdma_setup() -> Mmu<NullCartridge> {
        let mut mmu = Mmu::new(Bootrom::disabled(), NullCartridge);
        mmu.set_cgb_mode(true);
        for i in 0..0x100u16 {
            mmu.write(0xC000 + i, i as u8 + 1);
        }
        for (reg, val) in [(0x51, 0xC0), (0x52, 0x00), (0x53, 0x80), (0x54, 0x00)] {
            mmu.write(0xFF00 | reg, val);
        }
        mmu
    }

    fn transferred_blocks(mmu: &Mmu<NullCartridge>) -> usize {
        let (vram, _) = mmu.ppu.memory_snapshot();
        (0..16).filter(|b| vram[0][b * 16] == (b * 16) as u8 + 1).count()
    }

    #[test]
    fn general_dma_completes_immediately() {
        let mut mmu = cgb_with_hdma_setup();
        mmu.write(0xFF55, 0x02);
        assert_eq!(transferred_blocks(&mmu), 3);
        assert_eq!(mmu.read(0xFF55), 0xFF);
    }

    /// HBlank に入り、CPU が今の命令を終えて止まるまで進めたのと同じ状態にする。
    fn run_hblank_dma(mmu: &mut Mmu<NullCartridge>) {
        mmu.request_hblank_dma();
        mmu.run_requested_hblank_dma();
    }

    #[test]
    fn hdma_stalls_cpu_for_8_cycles_per_block_and_2_more() {
        for (double_speed, value, expected) in [(false, 0x00, 10), (false, 0x02, 26), (true, 0x00, 18), (true, 0x02, 50)] {
            let mut mmu = cgb_with_hdma_setup();
            mmu.key1 = (double_speed as u8) << 7;
            mmu.write(0xFF55, value);
            assert_eq!(mmu.hdma_stall, expected);
            mmu.hdma_stall = 0;
            // HBlank DMA は 1 回に 1 ブロック
            mmu.write(0xFF55, 0x80 | value);
            assert_eq!(mmu.hdma_stall, if double_speed { 18 } else { 10 });
        }
    }

    /// HBlank DMA は HBlank に入ると要求され、CPU が止まるまでの書き込みが、そのブロックに反映される。
    #[test]
    fn writes_before_cpu_stops_affect_the_requested_block() {
        let start = || {
            let mut mmu = cgb_with_hdma_setup();
            mmu.write(0xFF40, 0x80);
            mmu.write(0xFF55, 0x84);
            mmu.request_hblank_dma();
            assert_eq!((transferred_blocks(&mmu), mmu.hdma_stall), (0, 10));
            mmu
        };
        let mut mmu = start();
        mmu.write(0xFF54, 0x20);
        mmu.run_requested_hblank_dma();
        let (vram, _) = mmu.ppu.memory_snapshot();
        assert_eq!((vram[0][0x00], vram[0][0x20]), (0, 1));

        // 取り消しても、要求済みのブロックは送られる。汎用 DMA は始まらない
        let mut mmu = start();
        mmu.write(0xFF55, 0x02);
        mmu.run_requested_hblank_dma();
        assert_eq!((transferred_blocks(&mmu), mmu.read(0xFF55), mmu.hdma_stall), (1, 0x81, 10));
        run_hblank_dma(&mut mmu);
        assert_eq!(transferred_blocks(&mmu), 1);
    }

    #[test]
    fn hblank_dma_can_be_stopped_and_reports_remaining() {
        let mut mmu = cgb_with_hdma_setup();
        mmu.write(0xFF40, 0x80); // モード 2 で始めるので、最初の 1 ブロックは次の HBlank
        mmu.write(0xFF55, 0x84);
        assert_eq!((transferred_blocks(&mmu), mmu.read(0xFF55)), (0, 0x04));
        run_hblank_dma(&mut mmu);
        assert_eq!((transferred_blocks(&mmu), mmu.read(0xFF55)), (1, 0x03));
        // bit7=0 の書き込みは停止であり、汎用 DMA を始めない
        mmu.write(0xFF55, 0x03);
        run_hblank_dma(&mut mmu);
        assert_eq!((transferred_blocks(&mmu), mmu.read(0xFF55)), (1, 0x83));
    }

    /// HALT 中は止まり、HALT 中に入った HBlank で復帰したときだけ、その場で 1 ブロック送る。
    #[test]
    fn hblank_dma_pauses_while_cpu_is_halted() {
        // モード 2 の先頭で HALT に入ってから、復帰するまでの M-cycle 数と、送られるブロック数
        for (halted_cycles, expected) in [(40, 0), (100, 1), (114 + 10, 0), (114 + 100, 1)] {
            let mut mmu = cgb_with_hdma_setup();
            mmu.write(0xFF40, 0x80);
            (0..114).for_each(|_| _ = mmu.ppu.emulate_cycle());
            mmu.write(0xFF55, 0x84);
            mmu.on_halt();
            for _ in 0..halted_cycles {
                mmu.ppu.hblank_trigger = false;
                mmu.ppu.emulate_cycle();
                if mmu.ppu.hblank_trigger {
                    run_hblank_dma(&mut mmu);
                }
            }
            assert_eq!(transferred_blocks(&mmu), 0);
            mmu.on_unhalt();
            assert_eq!(transferred_blocks(&mmu), expected, "{halted_cycles}");
        }
        // HBlank 中に HALT に入ったときは、その HBlank の分は送り終えている
        let mut mmu = cgb_with_hdma_setup();
        mmu.write(0xFF55, 0x84); // LCD OFF はモード 0 なので、すぐに 1 ブロック送る
        mmu.run_requested_hblank_dma();
        mmu.on_halt();
        mmu.on_unhalt();
        assert_eq!(transferred_blocks(&mmu), 1);
    }

    /// HBlank DMA の始まる時刻は SCX の端数で変わる。同じ M-cycle に割り込みも受け付けられるなら、割り込みが先になる。
    #[test]
    fn hblank_dma_start_depends_on_scx_and_yields_to_simultaneous_irq() {
        for (scx, delay) in [(0, 0), (1, 0), (2, 1), (3, 1), (4, 0)] {
            for (ie, yields) in [(0, false), (0x04, true)] {
                let mut mmu = cgb_with_hdma_setup();
                mmu.write(0xFF43, scx);
                mmu.write(0xFF40, 0x80);
                (0..114).for_each(|_| _ = mmu.ppu.emulate_cycle());
                mmu.write(0xFF55, 0x84);
                mmu.if_ = 0x04;
                let mut since_hblank = 0;
                while mmu.hdma_stall == 0 {
                    since_hblank += mmu.ppu.in_hblank() as u32;
                    mmu.ppu.hblank_trigger = false;
                    mmu.ppu.emulate_cycle();
                    // IF への書き込みは、転送の始まりを取り消さない
                    mmu.ppu.on_if_write(0xFF);
                    if mmu.ppu.hblank_trigger {
                        mmu.on_hblank_trigger(ie);
                    }
                }
                assert_eq!((since_hblank, mmu.hblank_dma_yields), (delay, yields), "scx={scx}");
                mmu.run_requested_hblank_dma();
                assert_eq!((transferred_blocks(&mmu), mmu.hblank_dma_yields), (1, false));
            }
        }
    }

    #[test]
    fn hblank_dma_started_with_lcd_off_sends_first_block() {
        let mut mmu = cgb_with_hdma_setup();
        mmu.write(0xFF55, 0x81);
        mmu.run_requested_hblank_dma();
        assert_eq!((transferred_blocks(&mmu), mmu.read(0xFF55)), (1, 0x00));
    }

    #[test]
    fn cgb_register_fixed_bits_and_bank_0_alias() {
        let mut mmu = cgb_with_hdma_setup();
        mmu.write(0xFF68, 0x81);
        mmu.write(0xFF6A, 0x02);
        assert_eq!((mmu.read(0xFF68), mmu.read(0xFF6A)), (0xC1, 0x42));
        mmu.write(0xFF70, 1);
        mmu.write(0xD000, 0x55);
        mmu.write(0xFF70, 2);
        mmu.write(0xFF70, 0);
        assert_eq!((mmu.read(0xFF70), mmu.read(0xD000)), (0xF8, 0x55));
    }

    #[test]
    fn cgb_registers_do_not_exist_on_dmg() {
        let mut mmu = Mmu::new(Bootrom::disabled(), NullCartridge);
        mmu.write(0xD000, 0x12);
        for reg in 0xFF4C..=0xFF7Fu16 {
            mmu.write(reg, 0x83);
            assert_eq!(mmu.read(reg), 0xFF, "{reg:#06x}");
        }
        assert_eq!(mmu.read(0xD000), 0x12, "SVBK で WRAM バンクが切り替わらないこと");
    }

    /// 転送元が `page` の OAM DMA を、`position` 番目のバイトを転送する M-cycle まで進める。
    fn transferring(cgb: bool, page: u8, position: u32) -> Mmu<NullCartridge> {
        let mut mmu = Mmu::new(Bootrom::disabled(), NullCartridge);
        mmu.set_cgb_mode(cgb);
        for addr in 0x8000..0xA000u16 {
            mmu.write(addr, 0x65);
        }
        for addr in 0xC000..0xE000u16 {
            mmu.write(addr, if addr < 0xD000 { 0x76 } else { 0x87 });
        }
        mmu.write(0xFF46, page);
        mmu.advance_oam_dma(2 + position, 0);
        mmu
    }

    fn oam(mmu: &Mmu<NullCartridge>, position: usize) -> u8 {
        mmu.ppu.memory_snapshot().1[position]
    }

    #[test]
    fn oam_dma_transfers_one_byte_per_cycle() {
        let mut mmu = transferring(false, 0xC0, 10);
        assert_eq!((oam(&mmu, 9), oam(&mmu, 10)), (0x76, 0x00));
        // HRAM からは転送元を変えられ、続きのバイトから反映される
        mmu.write(0xFF46, 0xD0);
        mmu.advance_oam_dma(2, 0);
        assert_eq!((oam(&mmu, 10), oam(&mmu, 11), oam(&mmu, 12)), (0x76, 0x87, 0x00));
        mmu.advance_oam_dma(160, 0);
        assert_eq!((oam(&mmu, 0), oam(&mmu, 159)), (0x87, 0x87));
        assert_eq!(mmu.read(0xFE00), 0x87);
    }

    /// (CGB か, 転送元, CPU の番地, CPU が読む値, そのとき OAM に書かれる値)。NullCartridge は 0xFF を返す。
    #[test]
    fn cpu_reads_the_transferred_byte_on_the_same_bus() {
        for (cgb, page, addr, read, transferred) in [
            (false, 0xC0, 0x1000, 0x76, 0x76),
            (false, 0xC0, 0xA000, 0x76, 0x76),
            (false, 0xC0, 0xFDFF, 0x76, 0x76),
            (false, 0xC0, 0x8000, 0x65, 0x76),
            (false, 0xF0, 0xC000, 0x87, 0x87),
            (false, 0x80, 0x9000, 0x65, 0x65),
            (false, 0x80, 0xC000, 0x76, 0x65),
            (true, 0xC0, 0x1000, 0xFF, 0x76),
            (true, 0xC0, 0xD000, 0x76, 0x76),
            (true, 0xC0, 0xF000, 0x76, 0x76),
            (true, 0x80, 0x9000, 0x65, 0x00),
            (true, 0x80, 0xD000, 0x87, 0x65),
            (true, 0xE0, 0x1000, 0xFF, 0xFF),
            // WRAM の番地の bit 12 は転送元のものになる
            (true, 0x00, 0xD000, 0x76, 0xFF),
            (true, 0x10, 0xC000, 0x87, 0xFF),
            (true, 0xF0, 0xC000, 0x87, 0xFF),
            // OAM は塞がれ、HRAM と I/O は競合しない
            (true, 0xC0, 0xFE00, 0xFF, 0x76),
            (true, 0xC0, 0xFF46, 0xC0, 0x76),
        ] {
            let mut mmu = transferring(cgb, page, 10);
            let ctx = format!("cgb={cgb} page={page:#04x} addr={addr:#06x}");
            assert_eq!(mmu.read(addr), read, "{ctx}");
            mmu.advance_oam_dma(1, 0);
            assert_eq!(oam(&mmu, 10), transferred, "{ctx}");
            mmu.advance_oam_dma(200, 0);
            assert_eq!(mmu.read(0xD123), 0x87, "{ctx}: 転送後は元に戻る");
        }
    }

    /// (CGB か, 転送元, CPU の番地, OAM に書かれる値, その番地に残る値)。書く値は 0xF0。
    #[test]
    fn conflicting_writes_change_the_transferred_byte_instead_of_memory() {
        for (cgb, page, addr, transferred, kept) in [
            (false, 0x00, 0xC000, 0xF0, 0x76),
            (false, 0xC0, 0xC000, 0x70, 0x76),
            (false, 0x80, 0x8000, 0xF0, 0x65),
            (false, 0x80, 0xC000, 0x65, 0xF0),
            (true, 0x00, 0xA000, 0xF0, 0xFF),
            (true, 0x00, 0xC000, 0xFF, 0xF0),
            (true, 0xC0, 0xC000, 0x76, 0x76),
            (true, 0x80, 0x8000, 0x00, 0x65),
        ] {
            let mut mmu = transferring(cgb, page, 10);
            mmu.write(addr, 0xF0);
            mmu.advance_oam_dma(1, 0);
            let ctx = format!("cgb={cgb} page={page:#04x} addr={addr:#06x}");
            assert_eq!(oam(&mmu, 10), transferred, "{ctx}");
            mmu.advance_oam_dma(200, 0);
            assert_eq!(mmu.read(addr), kept, "{ctx}");
        }
    }

    #[test]
    fn bank_switch_takes_effect_from_the_next_transferred_byte() {
        let mut mmu = transferring(true, 0xD0, 10);
        mmu.write(0xFF70, 2);
        mmu.advance_oam_dma(2, 0);
        assert_eq!((oam(&mmu, 10), oam(&mmu, 11)), (0x87, 0x00));
    }

    /// OAM の後ろは、DMG では 0、CGB では RAM で、どちらも OAM と同じ間だけ塞がれる。
    #[test]
    fn area_after_oam_is_ram_on_cgb_and_zero_on_dmg() {
        for (cgb, expected) in [(false, [0x00, 0x00]), (true, [0x12, 0x34])] {
            let mut mmu = Mmu::new(Bootrom::disabled(), NullCartridge);
            mmu.set_cgb_mode(cgb);
            let read = |mmu: &Mmu<NullCartridge>| [mmu.read(0xFEA0), mmu.read(0xFEFF)];
            mmu.write(0xFEA0, 0x12);
            mmu.write(0xFEFF, 0x34);
            assert_eq!(read(&mmu), expected);

            mmu.write(0xFF46, 0xC0);
            mmu.advance_oam_dma(2, 0);
            mmu.write(0xFEA0, 0x56);
            assert_eq!(read(&mmu), [0xFF, 0xFF]);
            mmu.advance_oam_dma(160, 0);
            assert_eq!(read(&mmu), expected);

            mmu.write(0xFF40, 0x80);
            (0..40).for_each(|_| _ = mmu.ppu.emulate_cycle());
            assert_eq!(mmu.read(0xFF41) & 3, 3);
            mmu.write(0xFEA0, 0x56);
            assert_eq!(read(&mmu), [0xFF, 0xFF]);
            mmu.write(0xFF40, 0x00);
            assert_eq!(read(&mmu), expected);
        }
    }

    #[test]
    fn div_write_clocks_apu_frame_sequencer_on_falling_edge() {
        let mut mmu = Mmu::new(Bootrom::disabled(), NullCartridge);
        mmu.write(0xFF26, 0x80);
        mmu.write(0xFF16, 63); // CH2 length = 1
        mmu.write(0xFF17, 0xF0);
        mmu.write(0xFF19, 0xC0); // trigger + length enable

        // DIV bit 4 (counter bit 10) が 0 のときの書き込みは立ち下がりにならず CH2 は止まらない
        mmu.timer.set_counter(0x3FF);
        mmu.write(0xFF04, 0);
        assert_eq!(mmu.read(0xFF26) & 0x02, 0x02);

        // DIV bit 4 (counter bit 10) が 1 のときの書き込みは立ち下がりとなり、即座に Length が 0 になる
        mmu.timer.set_counter(0x400);
        mmu.write(0xFF04, 0);
        assert_eq!(mmu.read(0xFF26) & 0x02, 0x00);
    }
}
