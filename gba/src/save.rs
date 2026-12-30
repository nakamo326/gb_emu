//! カートリッジのセーブメモリ。0x0E000000 からの 8bit バスに載る。

pub const SRAM_SIZE: usize = 0x1_0000;

#[cfg(feature = "alloc")]
pub(crate) type SaveBuf = alloc::boxed::Box<[u8]>;
#[cfg(not(feature = "alloc"))]
pub(crate) type SaveBuf = &'static mut [u8; SRAM_SIZE];

pub struct Backup {
    data: SaveBuf,
    /// 書き込みがあった（ホストのセーブファイル永続化判定用）
    pub dirty: bool,
}

impl Backup {
    pub(crate) fn new(data: SaveBuf) -> Self {
        Self { data, dirty: false }
    }

    /// セーブファイルとして保存・復元する中身
    pub fn data(&self) -> &[u8] {
        &self.data[..]
    }

    pub fn data_mut(&mut self) -> &mut [u8] {
        &mut self.data[..]
    }

    pub(crate) fn read(&self, addr: u32) -> u8 {
        self.data[addr as usize & (SRAM_SIZE - 1)]
    }

    pub(crate) fn write(&mut self, addr: u32, val: u8) {
        self.data[addr as usize & (SRAM_SIZE - 1)] = val;
        self.dirty = true;
    }
}
