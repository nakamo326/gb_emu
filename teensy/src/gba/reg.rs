//! `imxrt-ral` にない、または HAL を通さないレジスタを番地で触る。

pub const CCM: u32 = 0x400F_C000;
pub const IOMUXC: u32 = 0x401F_8000;

#[derive(Clone, Copy)]
pub struct Reg(pub u32);

impl Reg {
    pub fn read(self) -> u32 {
        unsafe { (self.0 as *const u32).read_volatile() }
    }

    pub fn write(self, val: u32) {
        unsafe { (self.0 as *mut u32).write_volatile(val) }
    }

    /// `clear` のビットを消してから `set` のビットを立てる
    pub fn modify(self, clear: u32, set: u32) {
        self.write(self.read() & !clear | set);
    }
}
