/// CGB: 32KB WRAM（バンク 0 固定 0xC000–0xCFFF + バンク 1–7 を SVBK で 0xD000–0xDFFF に切替）
/// DMG: 8KB 相当（バンク 0 + バンク 1 固定）
pub struct WRam {
    data: [u8; 0x8000],
    /// 現在選択中のバンク番号（1–7、0 を書いたら 1 として扱う）
    svbk: u8,
    /// `svbk * 0x1000` を事前計算した 0xD000 域のベースオフセット（0x1000..=0x7000）
    bank1_offset: usize,
}

impl WRam {
    pub fn new() -> Self {
        Self {
            data: [0; 0x8000],
            svbk: 1,
            bank1_offset: 0x1000,
        }
    }

    /// スタック上に 32KB の一時コピーを作らず、`dst` を直接初期化する。
    ///
    /// # Safety
    /// `dst` はアラインされた書き込み可能な `WRam` 領域を指していること。
    pub unsafe fn init_in_place(dst: *mut Self) {
        unsafe {
            core::ptr::write_bytes(dst, 0, 1);
            core::ptr::addr_of_mut!((*dst).svbk).write(1);
            core::ptr::addr_of_mut!((*dst).bank1_offset).write(0x1000);
        }
    }

    /// SVBK (0xFF70) 読み取り
    pub fn read_svbk(&self) -> u8 {
        // 上位 5bit は 1 固定
        self.svbk | 0xF8
    }

    /// SVBK (0xFF70) 書き込み
    pub fn write_svbk(&mut self, val: u8) {
        let n = val & 0x07;
        let bank = if n == 0 { 1 } else { n };
        self.svbk = bank;
        self.bank1_offset = (bank as usize) << 12;
    }

    #[inline(always)]
    pub fn read(&self, addr: u16) -> u8 {
        let base = if (addr & 0x1000) == 0 { 0 } else { self.bank1_offset };
        self.data[(base | (addr as usize & 0x0FFF)) & 0x7FFF]
    }

    #[inline(always)]
    pub fn write(&mut self, addr: u16, val: u8) {
        let base = if (addr & 0x1000) == 0 { 0 } else { self.bank1_offset };
        self.data[(base | (addr as usize & 0x0FFF)) & 0x7FFF] = val;
    }

    /// 256 バイト境界 (`addr & 0xFF == 0`) から 160 バイト分の OAM DMA ソーススライスを返す。
    #[inline(always)]
    pub fn oam_dma_slice(&self, src_base: u16) -> &[u8] {
        let base = if (src_base & 0x1000) == 0 { 0 } else { self.bank1_offset };
        let off = (base | (src_base as usize & 0x0F00)) & 0x7F00;
        &self.data[off..off + 0xA0]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wram_banking_and_oam_dma_slice() {
        let mut wram = WRam::new();
        wram.write(0xC005, 0x11);
        wram.write(0xD005, 0x22); // バンク 1
        assert_eq!(wram.read(0xC005), 0x11);
        assert_eq!(wram.read(0xD005), 0x22);

        wram.write_svbk(0); // 0 はバンク 1 扱い
        assert_eq!(wram.read(0xD005), 0x22);

        wram.write_svbk(3);
        wram.write(0xD200, 0xAB);
        wram.write(0xD29F, 0xCD);
        assert_eq!(wram.read(0xD005), 0x00);
        let s = wram.oam_dma_slice(0xD200);
        assert_eq!(s.len(), 0xA0);
        assert_eq!(s[0], 0xAB);
        assert_eq!(s[0x9F], 0xCD);
    }
}
