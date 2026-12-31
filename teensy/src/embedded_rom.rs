//! ファームウェアに埋め込んだ ROM を Flash に置く。

/// 32bit で読めるように、先頭をキャッシュラインに揃える
#[repr(C, align(32))]
pub struct Aligned<const N: usize>(pub [u8; N]);

/// 環境変数 `$env` のファイルを `.xip` に置き、`&'static [u8]` の `ROM` として見せる。
/// `.xip` は RAM へ写されない区画で、普通の `static` のままだと DTCM に入りきらない。
macro_rules! embed_rom {
    ($env:literal) => {
        #[unsafe(link_section = ".xip.rom")]
        static ROM_DATA: embedded_rom::Aligned<{ include_bytes!(env!($env)).len() }> =
            embedded_rom::Aligned(*include_bytes!(env!($env)));
        static ROM: &[u8] = &ROM_DATA.0;
    };
}
pub(crate) use embed_rom;
