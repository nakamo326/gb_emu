//! 音の合成と Direct Sound の DMA。
#![cfg(all(feature = "alloc", not(feature = "scanline-only")))]

use gba_core::apu::SAMPLE_RATE;
use gba_core::gba::Gba;

const EWRAM: u32 = 0x0200_0000;
const IO: u32 = 0x0400_0000;

/// CPU は無限ループのまま、音の電源を入れて PSG を左右から最大で出す。
fn sound_gba() -> Gba {
    let mut gba = Gba::new(0xEAFF_FFFEu32.to_le_bytes().to_vec(), None);
    gba.bus.write16(IO + 0x84, 0x0080);
    gba.bus.write16(IO + 0x80, 0xFF77);
    gba.bus.write16(IO + 0x82, 0x0002);
    gba
}

fn record(gba: &mut Gba, seconds: f32) -> Vec<[i16; 2]> {
    let len = (SAMPLE_RATE as f32 * seconds) as usize;
    let mut out = Vec::new();
    while out.len() < len {
        gba.run_frame();
        out.extend_from_slice(gba.bus.apu.samples());
        gba.bus.apu.clear_samples();
    }
    out.truncate(len);
    out
}

/// 負から正へ変わった回数。1 秒ぶんなら周波数になる
fn rising_edges(samples: &[[i16; 2]]) -> usize {
    samples.windows(2).filter(|w| w[0][0] <= 0 && w[1][0] > 0).count()
}

fn peak(samples: &[[i16; 2]]) -> i16 {
    samples.iter().map(|s| s[0].max(s[1])).max().unwrap()
}

#[test]
fn one_frame_yields_549_samples() {
    let mut gba = sound_gba();
    let n = record(&mut gba, 1.0).len();
    assert_eq!(n, SAMPLE_RATE as usize);
    gba.run_frame();
    assert!((548..=550).contains(&gba.bus.apu.samples().len()));
}

#[test]
fn square_frequency_volume_and_panning() {
    for (cnt, freq_reg, enable) in [(0x62, 0x64, 0x1000), (0x68, 0x6C, 0x2000)] {
        let mut gba = sound_gba();
        gba.bus.write16(IO + 0x80, enable | 0x77); // 左だけ
        gba.bus.write16(IO + cnt, 0xF080); // 音量 15、50%
        gba.bus.write16(IO + freq_reg, 0x8000 | (2048 - 298)); // 131072 / 298 = 439.8Hz
        let s = record(&mut gba, 1.0);
        assert!((439..=440).contains(&rising_edges(&s)), "{}", rising_edges(&s));
        assert_eq!(peak(&s), 15 * 8 * 64);
        assert!(s.iter().all(|s| s[1] == 0));
    }
}

#[test]
fn length_envelope_and_sweep_stop_the_sound() {
    // 長さ 64/256 秒
    let mut gba = sound_gba();
    gba.bus.write16(IO + 0x68, 0xF080);
    gba.bus.write16(IO + 0x6C, 0xC400);
    assert_eq!(gba.bus.read16(IO + 0x84) & 0xF, 2);
    record(&mut gba, 0.24);
    assert_eq!(gba.bus.read16(IO + 0x84) & 0xF, 2);
    record(&mut gba, 0.03);
    assert_eq!(gba.bus.read16(IO + 0x84) & 0xF, 0);

    // 1/64 秒ごとに音量が 1 下がり、15/64 秒で消える。鳴っている扱いは続く
    let mut gba = sound_gba();
    gba.bus.write16(IO + 0x68, 0xF180);
    gba.bus.write16(IO + 0x6C, 0x8400);
    let s = record(&mut gba, 0.5);
    let at = |t: f32| (SAMPLE_RATE as f32 * t) as usize;
    assert_eq!(peak(&s[..at(0.01)]), 15 * 512);
    assert!((6..=8).contains(&(peak(&s[at(0.12)..at(0.13)]) / 512)));
    assert_eq!(peak(&s[at(0.25)..]), 0);
    assert_eq!(gba.bus.read16(IO + 0x84) & 0xF, 2);

    // 上昇スイープが 2047 を超えると止まる
    let mut gba = sound_gba();
    gba.bus.write16(IO + 0x60, 0x0011);
    gba.bus.write16(IO + 0x62, 0xF080);
    gba.bus.write16(IO + 0x64, 0x8400);
    assert_eq!(gba.bus.read16(IO + 0x84) & 0xF, 1);
    record(&mut gba, 0.05);
    assert_eq!(gba.bus.read16(IO + 0x84) & 0xF, 0);
}

#[test]
fn wave_plays_selected_bank() {
    let mut gba = sound_gba();
    // バンク 1 を選んでいる間は、バンク 0 に書かれる
    gba.bus.write16(IO + 0x70, 0x0040);
    for i in 0..8 {
        gba.bus.write16(IO + 0x90 + i * 2, if i < 4 { 0xFFFF } else { 0 });
    }
    gba.bus.write16(IO + 0x70, 0x0000);
    for i in 0..8 {
        gba.bus.write16(IO + 0x90 + i * 2, 0x7777);
    }
    gba.bus.write16(IO + 0x70, 0x0080);
    gba.bus.write16(IO + 0x72, 0x2000);
    gba.bus.write16(IO + 0x74, 0x8000 | (2048 - 128)); // 65536 / 128 = 512Hz
    let s = record(&mut gba, 1.0);
    assert!((511..=512).contains(&rising_edges(&s)));
    assert_eq!(peak(&s), 15 * 512);

    gba.bus.write16(IO + 0x70, 0x00C0);
    let s = record(&mut gba, 0.1);
    assert!(s[1000..].iter().all(|s| s[0] == -512), "バンク 1 は一定値 7");
}

#[test]
fn noise_7bit_repeats_after_127_steps() {
    let mut gba = sound_gba();
    gba.bus.write16(IO + 0x78, 0xF000);
    // 524288 / 1 / 2^(3+1) = 32768Hz。1 サンプルで 1 ステップ
    gba.bus.write16(IO + 0x7C, 0x8039);
    let s = record(&mut gba, 0.1);
    let tail = &s[1000..];
    assert_eq!(tail[..127], tail[127..254]);
    assert!(tail[..127].iter().any(|s| s[0] > 0) && tail[..127].iter().any(|s| s[0] < 0));
    assert_ne!(tail[..64], tail[64..128]);
}

#[test]
fn direct_sound_streams_by_dma() {
    let mut gba = sound_gba();
    for i in 0..0x1_0000 {
        gba.bus.write8(EWRAM + i, (i % 251) as u8);
    }
    gba.bus.write16(IO + 0x82, 0x0B04); // A: 100%、左右、タイマー 0、FIFO を空に
    gba.bus.write32(IO + 0xBC, EWRAM);
    gba.bus.write32(IO + 0xC0, IO + 0xA0);
    gba.bus.write32(IO + 0xC4, 0xB640_0000); // 32bit、FIFO、リピート。語数は無視される
    gba.bus.write16(IO + 0x100, (0x1_0000 - 1024) as u16); // 16384Hz = 2 サンプルごと
    gba.bus.write16(IO + 0x102, 0x0080);
    let s = record(&mut gba, 0.5);

    let start = s.iter().position(|s| s[0] == 256).expect("音が出ない"); // 値 1
    for i in 0..4000 {
        let want = ((1 + i) % 251) as u8 as i8 as i16 * 256;
        assert_eq!(s[start + i * 2], [want, want], "{i} 番目");
        assert_eq!(s[start + i * 2 + 1], [want, want]);
    }
    assert_ne!(gba.bus.read16(IO + 0xC6) & 0x8000, 0, "リピートの DMA は有効なまま");
}

#[test]
fn power_off_silences_and_resets_psg() {
    let mut gba = sound_gba();
    gba.bus.write16(IO + 0x68, 0xF080);
    gba.bus.write16(IO + 0x6C, 0x8400);
    gba.bus.write16(IO + 0x84, 0);
    assert_eq!(gba.bus.read16(IO + 0x68), 0);
    assert_eq!(gba.bus.read16(IO + 0x82), 2);
    gba.bus.write16(IO + 0x68, 0xF080); // 切れている間は書けない
    assert_eq!(gba.bus.read16(IO + 0x68), 0);
    assert_eq!(peak(&record(&mut gba, 0.05)), 0);
}
