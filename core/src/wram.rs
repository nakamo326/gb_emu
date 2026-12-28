/// CGB: 32KB WRAM（バンク 0 固定 0xC000–0xCFFF + バンク 1–7 を SVBK で 0xD000–0xDFFF に切替）
/// DMG: 8KB 相当（バンク 0 + バンク 1 固定）
pub struct WRam {
    banks: [[u8; 0x1000]; 8],
    /// 現在選択中のバンク番号（1–7、0 を書いたら 1 として扱う）
    svbk: u8,
}

impl WRam {
    pub fn new() -> Self {
        Self { banks: [[0; 0x1000]; 8], svbk: 1 }
    }

    /// SVBK (0xFF70) 読み取り
    pub fn read_svbk(&self) -> u8 {
        // 上位 5bit は 1 固定
        self.svbk | 0xF8
    }

    /// SVBK (0xFF70) 書き込み
    pub fn write_svbk(&mut self, val: u8) {
        let n = val & 0x07;
        self.svbk = if n == 0 { 1 } else { n };
    }

    #[inline(always)]
    pub fn read(&self, addr: u16) -> u8 {
        let bank = if (addr & 0x1000) == 0 {
            0
        } else {
            (self.svbk & 0x07) as usize
        };
        self.banks[bank][(addr & 0x0FFF) as usize]
    }

    #[inline(always)]
    pub fn write(&mut self, addr: u16, val: u8) {
        let bank = if (addr & 0x1000) == 0 {
            0
        } else {
            (self.svbk & 0x07) as usize
        };
        self.banks[bank][(addr & 0x0FFF) as usize] = val;
    }

    /// 256 バイト境界 (`addr & 0xFF == 0`) から 160 バイト分の OAM DMA ソーススライスを返す。
    #[inline(always)]
    pub fn oam_dma_slice(&self, src_base: u16) -> &[u8] {
        let bank = if (src_base & 0x1000) == 0 {
            0
        } else {
            (self.svbk & 0x07) as usize
        };
        let off = (src_base & 0x0F00) as usize;
        &self.banks[bank][off..off + 0xA0]
    }
}
