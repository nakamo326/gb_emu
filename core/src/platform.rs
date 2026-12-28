//! プラットフォーム抽象トレイト群（表示・音声・カートリッジバス）。
//! 入力は [`crate::input::InputSource`] を使う。

/// 160x144 の RGB555 ピクセルバッファを表示する。
/// bits 0-4=R, bits 5-9=G, bits 10-14=B（GBC ネイティブ形式）
pub trait Display {
    fn draw(&mut self, buffer: &[u16]);
}

/// ステレオ f32 サンプルを出力先へ渡す。
pub trait AudioSink {
    fn push(&mut self, left: f32, right: f32);

    /// APU 内部の整数積算値 (`left_acc`, `right_acc`, `acc_n`) を直接受け取る高速パス。
    /// デフォルト実装は従来通り `f32` に正規化して [`Self::push`] へ転送する。
    /// 整数 DAC 向け実装（Teensy I2S 等）はこれをオーバーライドすることで
    /// サンプルごとの浮動小数点演算・型変換を排除できる。
    #[inline(always)]
    fn push_raw(&mut self, left_acc: u32, right_acc: u32, acc_n: u32) {
        if left_acc == 0 && right_acc == 0 {
            self.push(0.0, 0.0);
            return;
        }
        let inv = match acc_n {
            23 => 1.0 / (840.0 * 23.0),
            24 => 1.0 / (840.0 * 24.0),
            n => 1.0 / (840.0 * n as f32),
        };
        self.push(left_acc as f32 * inv, right_acc as f32 * inv);
    }
}

/// カートリッジ（ROM/外部RAM/MBC）へのバスアクセス抽象。
///
/// host はファイル ROM + MBC エミュレーション、teensy は実カートの
/// GPIO バス駆動でこれを実装する。0x0000–0x7FFF（ROM/MBC レジスタ）と
/// 0xA000–0xBFFF（外部 RAM）のアドレスが渡される。
pub trait CartridgeBus {
    fn read(&self, addr: u16) -> u8;
    /// ROM 領域 (`0x0000..=0x7FFF`) 専用の高速読み出し。
    /// 実カートドライバは `A15=0`・`/CS=H` 固定を前提に分岐を省略できる。
    #[inline(always)]
    fn read_rom(&self, addr: u16) -> u8 {
        self.read(addr)
    }
    fn write(&mut self, addr: u16, val: u8);
}

/// 表示を破棄する no-op 実装（ヘッドレス/テスト用）。
pub struct NullDisplay;

impl Display for NullDisplay {
    fn draw(&mut self, _: &[u16]) {}
}

/// 音声を破棄する no-op 実装。
pub struct NullAudio;

impl AudioSink for NullAudio {
    #[inline(always)]
    fn push(&mut self, _: f32, _: f32) {}
    #[inline(always)]
    fn push_raw(&mut self, _: u32, _: u32, _: u32) {}
}

/// カート未装着（読み出しは常に 0xFF）。
pub struct NullCartridge;

impl CartridgeBus for NullCartridge {
    fn read(&self, _: u16) -> u8 {
        0xFF
    }
    fn write(&mut self, _: u16, _: u8) {}
}
