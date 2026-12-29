// `r` 内の位置。16bit ペア (BC/DE/HL) をリトルエンディアンの隣接 2 バイトに置き、
// 1 回のハーフワードアクセスで読み書きできるようにする。
pub const REG_C: usize = 0;
pub const REG_B: usize = 1;
pub const REG_E: usize = 2;
pub const REG_D: usize = 3;
pub const REG_L: usize = 4;
pub const REG_H: usize = 5;
pub const REG_A: usize = 6;
pub const REG_F: usize = 7;

#[derive(Clone, Copy, Debug, Default)]
pub struct Registers {
    pub pc: u16,
    pub sp: u16,
    /// 8-bit レジスタ配列。オペコードの 3bit レジスタ番号 `idx` (B=0..L=5, A=7) は `idx ^ 1` に対応する。
    /// `(HL)` に相当する番号 6 はレジスタ指定に使われないため、空いた位置へフラグ `F` を収めている。
    pub r: [u8; 8],
}

// AF，BC，DE，HL を 16 ビットレジスタとして扱う

impl Registers {
    pub fn new() -> Self {
        Self::default()
    }

    #[inline(always)]
    pub fn a(&self) -> u8 {
        self.r[REG_A]
    }
    #[inline(always)]
    pub fn set_a(&mut self, v: u8) {
        self.r[REG_A] = v;
    }
    #[inline(always)]
    pub fn f(&self) -> u8 {
        self.r[REG_F]
    }
    #[inline(always)]
    pub fn set_f(&mut self, v: u8) {
        self.r[REG_F] = v;
    }
    #[inline(always)]
    pub fn b(&self) -> u8 {
        self.r[REG_B]
    }
    #[inline(always)]
    pub fn set_b(&mut self, v: u8) {
        self.r[REG_B] = v;
    }
    #[inline(always)]
    pub fn c(&self) -> u8 {
        self.r[REG_C]
    }
    #[inline(always)]
    pub fn set_c(&mut self, v: u8) {
        self.r[REG_C] = v;
    }
    #[inline(always)]
    pub fn d(&self) -> u8 {
        self.r[REG_D]
    }
    #[inline(always)]
    pub fn set_d(&mut self, v: u8) {
        self.r[REG_D] = v;
    }
    #[inline(always)]
    pub fn e(&self) -> u8 {
        self.r[REG_E]
    }
    #[inline(always)]
    pub fn set_e(&mut self, v: u8) {
        self.r[REG_E] = v;
    }
    #[inline(always)]
    pub fn h(&self) -> u8 {
        self.r[REG_H]
    }
    #[inline(always)]
    pub fn set_h(&mut self, v: u8) {
        self.r[REG_H] = v;
    }
    #[inline(always)]
    pub fn l(&self) -> u8 {
        self.r[REG_L]
    }
    #[inline(always)]
    pub fn set_l(&mut self, v: u8) {
        self.r[REG_L] = v;
    }

    /// オペコードの 3bit レジスタ番号（0=B..5=L, 7=A）で直接読み出す。
    #[inline(always)]
    pub fn r8(&self, idx: u8) -> u8 {
        self.r[((idx ^ 1) & 7) as usize]
    }
    /// オペコードの 3bit レジスタ番号（0=B..5=L, 7=A）で直接書き込む。
    #[inline(always)]
    pub fn set_r8(&mut self, idx: u8, v: u8) {
        self.r[((idx ^ 1) & 7) as usize] = v;
    }

    /// オペコードの 2bit ペア番号（0=BC, 1=DE, 2=HL）で読み出す。
    #[inline(always)]
    pub fn pair(&self, p: u8) -> u16 {
        let i = (p & 3) as usize * 2;
        u16::from_le_bytes([self.r[i], self.r[i + 1]])
    }
    /// オペコードの 2bit ペア番号（0=BC, 1=DE, 2=HL）で書き込む。
    #[inline(always)]
    pub fn set_pair(&mut self, p: u8, val: u16) {
        let i = (p & 3) as usize * 2;
        [self.r[i], self.r[i + 1]] = val.to_le_bytes();
    }

    #[inline(always)]
    pub fn af(&self) -> u16 {
        (self.r[REG_A] as u16) << 8 | self.r[REG_F] as u16
    }

    #[inline(always)]
    pub fn bc(&self) -> u16 {
        u16::from_le_bytes([self.r[REG_C], self.r[REG_B]])
    }

    #[inline(always)]
    pub fn de(&self) -> u16 {
        u16::from_le_bytes([self.r[REG_E], self.r[REG_D]])
    }

    #[inline(always)]
    pub fn hl(&self) -> u16 {
        u16::from_le_bytes([self.r[REG_L], self.r[REG_H]])
    }

    #[inline(always)]
    pub fn write_af(&mut self, val: u16) {
        self.r[REG_A] = (val >> 8) as u8;
        self.r[REG_F] = (val & 0xF0) as u8;
    }

    #[inline(always)]
    pub fn write_bc(&mut self, val: u16) {
        [self.r[REG_C], self.r[REG_B]] = val.to_le_bytes();
    }

    #[inline(always)]
    pub fn write_de(&mut self, val: u16) {
        [self.r[REG_E], self.r[REG_D]] = val.to_le_bytes();
    }

    #[inline(always)]
    pub fn write_hl(&mut self, val: u16) {
        [self.r[REG_L], self.r[REG_H]] = val.to_le_bytes();
    }

    #[inline(always)]
    pub fn zf(&self) -> bool {
        (self.r[REG_F] & 0b1000_0000) != 0
    }

    #[inline(always)]
    pub fn nf(&self) -> bool {
        (self.r[REG_F] & 0b0100_0000) != 0
    }

    #[inline(always)]
    pub fn hf(&self) -> bool {
        (self.r[REG_F] & 0b0010_0000) != 0
    }

    #[inline(always)]
    pub fn cf(&self) -> bool {
        (self.r[REG_F] & 0b0001_0000) != 0
    }

    #[inline(always)]
    pub fn set_zf(&mut self, zf: bool) {
        if zf {
            self.r[REG_F] |= 0b1000_0000;
        } else {
            self.r[REG_F] &= 0b0111_1111;
        }
    }

    #[inline(always)]
    pub fn set_nf(&mut self, nf: bool) {
        if nf {
            self.r[REG_F] |= 0b0100_0000;
        } else {
            self.r[REG_F] &= 0b1011_1111;
        }
    }

    #[inline(always)]
    pub fn set_hf(&mut self, hf: bool) {
        if hf {
            self.r[REG_F] |= 0b0010_0000;
        } else {
            self.r[REG_F] &= 0b1101_1111;
        }
    }

    #[inline(always)]
    pub fn set_cf(&mut self, cf: bool) {
        if cf {
            self.r[REG_F] |= 0b0001_0000;
        } else {
            self.r[REG_F] &= 0b1110_1111;
        }
    }
}
