//! CGB 倍速ゲーム相当の合成ワークロード ROM。
//!
//! `perf_bench` のポーリング主体 ROM では見えない、実ゲームで支配的な処理を 1 フレームに詰め込む：
//! VBlank ISR（OAM DMA・BG パレット全転送・タイル差し替え）、HBlank DMA、サウンドドライバの
//! NRxx 書込、WRAM オブジェクト更新（CALL/PUSH/ジャンプテーブル/ROM テーブル参照）、memcpy、
//! ウィンドウ HUD、40 枚の 8x16 スプライト、4ch 発音。
//!
//! QEMU ベンチ (`tools/m7_bench`) からも `#[path]` で取り込むため alloc を使わない。

pub const ROM_SIZE: usize = 0x8000;

struct Asm<'a> {
    rom: &'a mut [u8],
    pc: usize,
}

impl Asm<'_> {
    fn org(&mut self, pc: usize) {
        self.pc = pc;
    }
    fn b(&mut self, bytes: &[u8]) {
        self.rom[self.pc..self.pc + bytes.len()].copy_from_slice(bytes);
        self.pc += bytes.len();
    }
    /// 3 バイト命令 (`op nn`)。
    fn w(&mut self, op: u8, addr: usize) {
        self.b(&[op, addr as u8, (addr >> 8) as u8]);
    }
    /// 後方への相対分岐。
    fn jr(&mut self, op: u8, target: usize) {
        let rel = target as isize - (self.pc as isize + 2);
        assert!((-128..=127).contains(&rel));
        self.b(&[op, rel as u8]);
    }
    /// 前方相対分岐の穴を開け、[`Self::land`] で着地点を埋める。
    fn jr_fwd(&mut self, op: u8) -> usize {
        self.b(&[op, 0]);
        self.pc
    }
    fn land(&mut self, hole: usize) {
        let rel = self.pc - hole;
        assert!(rel <= 127);
        self.rom[hole - 1] = rel as u8;
    }
    /// `LDH (reg), A` を伴う即値書込。
    fn io(&mut self, reg: u8, val: u8) {
        self.b(&[0x3E, val, 0xE0, reg]);
    }
}

const JR: u8 = 0x18;
const JR_NZ: u8 = 0x20;
const JR_Z: u8 = 0x28;
const JR_NC: u8 = 0x30;
const CALL: u8 = 0xCD;
const JP: u8 = 0xC3;

const SIN_TABLE: usize = 0x0200;
const PAL_TABLE: usize = 0x0300;
const MUSIC_TABLE: usize = 0x0340;
const JUMP_TABLE: usize = 0x0380;
const HRAM_DMA: usize = 0xFF90;

/// `rom` (`ROM_SIZE` バイト) へワークロードを書き込む。
pub fn build(rom: &mut [u8]) {
    rom[..ROM_SIZE].fill(0);
    rom[0x0143] = 0x80;
    for i in 0..256 {
        // 三角波テーブル
        let t = if i < 128 { i } else { 255 - i };
        rom[SIN_TABLE + i] = t as u8;
    }
    for i in 0..64 {
        rom[PAL_TABLE + i] = (i * 37 + 11) as u8;
        rom[MUSIC_TABLE + i] = (i * 29 + 3) as u8;
    }
    for i in 0x4000..ROM_SIZE {
        rom[i] = (i ^ (i >> 5)).wrapping_mul(73) as u8;
    }

    let mut a = Asm { rom, pc: 0 };
    let (vblank, stat) = (0x1000, 0x1200);
    a.org(0x40);
    a.w(JP, vblank);
    a.org(0x48);
    a.w(JP, stat);
    a.org(0x100);
    a.w(JP, 0x0400);

    // ---- サブルーチン群 ----
    // memcpy: HL=src, DE=dst, B=len
    a.org(0x0900);
    let memcpy = a.pc;
    a.b(&[0x2A, 0x12, 0x13, 0x05]);
    a.jr(JR_NZ, memcpy);
    a.b(&[0xC9]);

    // オブジェクト更新ハンドラ 4 種 (HL = obj + 2)
    let mut handlers = [0usize; 4];
    for (i, h) in handlers.iter_mut().enumerate() {
        a.org(0x0A00 + i * 0x40);
        *h = a.pc;
        // LD A,(HL); ADD i+1; LD (HL+),A; LD C,A; LD B,hi(SIN); LD A,(BC)
        a.b(&[0x7E, 0xC6, i as u8 + 1, 0x22, 0x4F, 0x06, (SIN_TABLE >> 8) as u8, 0x0A]);
        match i {
            0 => a.b(&[0xCB, 0x3F, 0x86, 0x22]),             // SRL A; ADD (HL); LD (HL+),A
            1 => a.b(&[0xE6, 0x3F, 0xC6, 0x20, 0x22]),       // AND $3F; ADD $20; LD (HL+),A
            2 => a.b(&[0x57, 0x7E, 0xCB, 0x7F, 0x7A, 0x22]), // LD D,A; LD A,(HL); BIT 7,A; LD A,D; LD (HL+),A
            _ => a.b(&[0xCB, 0x37, 0xEE, 0x55, 0x22]),       // SWAP A; XOR $55; LD (HL+),A
        }
        a.b(&[0x35, 0xC9]); // DEC (HL); RET
    }
    a.org(JUMP_TABLE);
    for h in handlers {
        a.b(&[h as u8, (h >> 8) as u8]);
    }

    // 全 40 オブジェクト更新 → シャドウ OAM 構築
    a.org(0x0B00);
    let update_objs = a.pc;
    a.b(&[0x21, 0x00, 0xC1, 0x11, 0x00, 0xC0, 0x06, 40]); // HL=$C100 DE=$C000 B=40
    let obj_loop = a.pc;
    a.b(&[0xC5, 0xD5, 0xE5]); // PUSH BC/DE/HL
    a.b(&[0x2A, 0x23, 0xE6, 0x03, 0x87]); // LD A,(HL+) type; INC HL; AND 3; ADD A
    a.b(&[0xE5, 0x6F, 0x26, (JUMP_TABLE >> 8) as u8, 0xCB, 0xFD]); // PUSH HL; L=A; H=hi; SET 7,L
    a.b(&[0x2A, 0x66, 0x6F, 0x54, 0x5D, 0xE1]); // LD A,(HL+); H=(HL); L=A; DE=HL; POP HL
    let ret_hole = a.pc;
    a.b(&[0x01, 0, 0, 0xC5, 0xD5, 0xC9]); // LD BC,ret; PUSH BC; PUSH DE; RET (擬似 CALL (DE))
    let ret = a.pc;
    a.rom[ret_hole + 1] = ret as u8;
    a.rom[ret_hole + 2] = (ret >> 8) as u8;
    a.b(&[0xE1, 0xD1, 0xE5]); // POP HL; POP DE; PUSH HL
    a.b(&[0x23, 0x23, 0x2A, 0xE6, 0x7F, 0xC6, 0x10, 0x12, 0x1C]); // y
    a.b(&[0x2A, 0xC6, 0x08, 0x12, 0x1C]); // x
    a.b(&[0x2A, 0xE6, 0x7E, 0x12, 0x1C]); // tile
    a.b(&[0x7E, 0xE6, 0x27, 0x12, 0x1C]); // attr
    a.b(&[0xE1, 0x01, 0x10, 0x00, 0x09, 0xC1, 0x05]); // POP HL; HL+=16; POP BC; DEC B
    a.jr(JR_NZ, obj_loop);
    a.b(&[0xC9]);

    // 16 × 16 AABB 当たり判定
    a.org(0x0C00);
    let collide = a.pc;
    a.b(&[0x11, 0x00, 0xC0, 0x0E, 16]); // DE=$C000 C=16
    let outer = a.pc;
    a.b(&[0x21, 0x40, 0xC0, 0x06, 16]); // HL=$C040 B=16
    let inner = a.pc;
    a.b(&[0x1A, 0x96]); // LD A,(DE); SUB (HL)
    let pos = a.jr_fwd(JR_NC);
    a.b(&[0x2F, 0x3C]); // CPL; INC A
    a.land(pos);
    a.b(&[0xFE, 0x08]); // CP 8
    let miss = a.jr_fwd(JR_NC);
    a.b(&[0xF0, 0x84, 0x3C, 0xE0, 0x84]); // HRAM ヒット数++
    a.land(miss);
    a.b(&[0x7D, 0xC6, 0x04, 0x6F, 0x05]); // L+=4; DEC B
    a.jr(JR_NZ, inner);
    a.b(&[0x7B, 0xC6, 0x04, 0x5F, 0x0D]); // E+=4; DEC C
    a.jr(JR_NZ, outer);
    a.b(&[0xC9]);

    // サウンドドライバ: 1 フレーム 8 レジスタ書込 (音域 256〜512Hz)
    a.org(0x0D00);
    let sound = a.pc;
    a.b(&[0xF0, 0x82, 0xE6, 0x3F, 0x6F, 0x26, (MUSIC_TABLE >> 8) as u8, 0xCB, 0xF5]); // HL=MUSIC|frame
    a.b(&[0x2A, 0xE0, 0x13, 0x3E, 0x06, 0xE0, 0x14]);
    a.b(&[0x2A, 0xE0, 0x18, 0x3E, 0x06, 0xE0, 0x19]);
    a.b(&[0x2A, 0xE0, 0x1D, 0x3E, 0x06, 0xE0, 0x1E]);
    a.b(&[0x3E, 0x20, 0xE0, 0x1C, 0x3E, 0x34, 0xE0, 0x22]);
    a.b(&[0xF0, 0x26, 0xEA, 0x00, 0xC5, 0xC9]); // NR52 読出 → WRAM

    // ---- VBlank ISR ----
    a.org(vblank);
    a.b(&[0xF5, 0xC5, 0xD5, 0xE5]);
    a.w(CALL, HRAM_DMA);
    a.b(&[0xF0, 0x82, 0x3C, 0xE0, 0x82]); // frame++
    a.b(&[0xE0, 0x43, 0xCB, 0x3F, 0xE0, 0x42]); // SCX=frame, SCY=frame/2
    // BG パレット 64 バイト転送
    a.io(0x68, 0x80);
    a.b(&[0x21, PAL_TABLE as u8, (PAL_TABLE >> 8) as u8, 0x06, 64]);
    let pal_loop = a.pc;
    a.b(&[0x2A, 0xE0, 0x69, 0x05]);
    a.jr(JR_NZ, pal_loop);
    // VRAM 差し替え 64 バイト (CPU コピー)
    a.b(&[0x11, 0x00, 0x82, 0x06, 64]);
    a.w(0x21, 0x5000);
    a.w(CALL, memcpy);
    // WRAM → VRAM HBlank DMA 32 ブロック
    a.io(0x51, 0xC6);
    a.io(0x52, 0x00);
    a.io(0x53, 0x04);
    a.io(0x54, 0x00);
    a.io(0x55, 0x9F);
    // ジョイパッド読出 (整定待ちの空読み込み)
    for sel in [0x20u8, 0x10] {
        a.io(0x00, sel);
        a.b(&[0xF0, 0x00, 0xF0, 0x00, 0xF0, 0x00, 0x2F, 0xE6, 0x0F, 0xE0, 0x85]);
    }
    a.b(&[0x3E, 0x01, 0xE0, 0x81]); // VBlank フラグ
    a.b(&[0xE1, 0xD1, 0xC1, 0xF1, 0xD9]);

    // ---- STAT (LYC) ISR: 走査線 72 でパレット 1 色を差し替え ----
    a.org(stat);
    a.b(&[0xF5]);
    a.io(0x68, 0x82);
    a.b(&[0xF0, 0x82, 0xE0, 0x69, 0xF1, 0xD9]);

    // ---- 初期化 ----
    a.org(0x0400);
    a.w(0x31, 0xDFF0);
    a.io(0x4D, 0x01);
    a.b(&[0x10, 0x00]); // STOP → 倍速
    a.io(0x40, 0x00); // LCD OFF
    // HRAM OAM DMA ルーチン
    for (i, &op) in [0x3E, 0xC0, 0xE0, 0x46, 0x3E, 0x28, 0x3D, 0x20, 0xFD, 0xC9].iter().enumerate() {
        a.io((HRAM_DMA + i) as u8, op);
    }
    // タイルデータ 4KB を両バンクへ、マップ/属性を設定
    for bank in [1u8, 0] {
        a.io(0x4F, bank);
        a.w(0x21, 0x4000 + bank as usize * 0x1000);
        a.w(0x11, 0x8000);
        a.w(0x01, 0x1000);
        let l = a.pc;
        a.b(&[0x2A, 0x12, 0x13, 0x0B, 0x78, 0xB1]);
        a.jr(JR_NZ, l);
        a.w(0x21, 0x9800);
        a.w(0x01, 0x0800);
        let l = a.pc;
        a.b(&[0x7D, 0xAC]); // A = L ^ H
        if bank == 1 {
            a.b(&[0xE6, 0x6F]); // 属性: 反転・バンク・パレット
        }
        a.b(&[0x22, 0x0B, 0x78, 0xB1]);
        a.jr(JR_NZ, l);
    }
    // OBJ パレット
    a.io(0x6A, 0x80);
    a.w(0x21, PAL_TABLE);
    a.b(&[0x06, 64]);
    let l = a.pc;
    a.b(&[0x2A, 0x2F, 0xE0, 0x6B, 0x05]);
    a.jr(JR_NZ, l);
    // オブジェクト / DMA 元 WRAM を ROM から充填
    a.w(0x21, 0x6000);
    a.w(0x11, 0xC100);
    a.w(0x01, 0x0A00);
    let l = a.pc;
    a.b(&[0x2A, 0x12, 0x13, 0x0B, 0x78, 0xB1]);
    a.jr(JR_NZ, l);
    // サウンド: 4ch 発音
    a.io(0x26, 0x80);
    a.io(0x24, 0x77);
    a.io(0x25, 0xFF);
    a.io(0x11, 0x80);
    a.io(0x12, 0xF0);
    a.io(0x16, 0x40);
    a.io(0x17, 0xC0);
    a.io(0x1A, 0x80);
    for i in 0..16u8 {
        a.io(0x30 + i, i.wrapping_mul(0x1F) ^ 0x5A);
    }
    a.io(0x21, 0x80);
    a.io(0x22, 0x34);
    for r in [0x14u8, 0x19, 0x1E, 0x23] {
        a.io(r, 0x84);
    }
    // PPU / 割込
    a.io(0x4A, 128); // WY
    a.io(0x4B, 7); // WX
    a.io(0x45, 72); // LYC
    a.io(0x41, 0x40);
    a.io(0x40, 0xF7);
    a.b(&[0xAF, 0xE0, 0x0F]);
    a.io(0xFF, 0x03);
    a.b(&[0xFB]);

    // ---- メインループ ----
    let main_loop = a.pc;
    a.w(CALL, sound);
    a.w(CALL, update_objs);
    a.w(CALL, collide);
    // SVBK 切替 + 256 バイト ROM→WRAM コピー
    a.io(0x70, 0x02);
    a.w(0x21, 0x7000);
    a.w(0x11, 0xD000);
    a.b(&[0x06, 0x00]);
    a.w(CALL, memcpy);
    a.io(0x70, 0x01);
    // VBlank 待ち (HALT)
    let wait = a.pc;
    a.b(&[0x76, 0x00, 0xF0, 0x81, 0xA7]);
    a.jr(JR_Z, wait);
    a.b(&[0xAF, 0xE0, 0x81]);
    a.jr(JR, main_loop);
}
