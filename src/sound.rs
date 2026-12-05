use std::sync::OnceLock;
use windows::core::PCWSTR;
use windows::Win32::Media::Audio::{PlaySoundW,SND_MEMORY,SND_ASYNC,SND_NODEFAULT};
static WAV: OnceLock<Vec<u8>> = OnceLock::new();
fn make_wav() -> Vec<u8> {
    let rate=22050u32; let samples=(rate as f32*0.045) as u32; let size=samples*2;
    let mut b=Vec::with_capacity(44+size as usize);
    b.extend(b"RIFF");b.extend((36+size).to_le_bytes());b.extend(b"WAVEfmt ");b.extend(16u32.to_le_bytes());
    b.extend(1u16.to_le_bytes());b.extend(1u16.to_le_bytes());b.extend(rate.to_le_bytes());b.extend((rate*2).to_le_bytes());b.extend(2u16.to_le_bytes());b.extend(16u16.to_le_bytes());b.extend(b"data");b.extend(size.to_le_bytes());
    for i in 0..samples { let t=i as f32/rate as f32;let sample=((t*880.0*std::f32::consts::TAU).sin()+0.4*(t*1320.0*std::f32::consts::TAU).sin())*(-t*95.0).exp()*6500.0;b.extend((sample as i16).to_le_bytes()); }
    b
}
pub fn play_copy_sound() { let b=WAV.get_or_init(make_wav); unsafe { let _ = PlaySoundW(PCWSTR(b.as_ptr().cast()),None,SND_MEMORY|SND_ASYNC|SND_NODEFAULT); } }
#[cfg(test)] mod tests {
    #[test] fn riff_pcm_header() { let b=super::make_wav();assert_eq!(&b[..4],b"RIFF");assert_eq!(&b[8..16],b"WAVEfmt ");assert_eq!(u32::from_le_bytes(b[4..8].try_into().unwrap()) as usize+8,b.len());assert_eq!(u32::from_le_bytes(b[40..44].try_into().unwrap()) as usize+44,b.len());assert!(b.len()<4096); }
}
