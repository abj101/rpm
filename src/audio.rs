//! Raw microphone capture through WASAPI. Audio stays in memory and is never written to disk.
#![allow(dead_code)] // until calibration uses it

use crate::hw::Res;
use std::{
    ptr::null_mut,
    thread::sleep,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Devices::FunctionDiscovery::{PKEY_Device_EnumeratorName, PKEY_Device_FriendlyName},
        Foundation::{PROPERTYKEY, RPC_E_CHANGED_MODE, VARIANT_TRUE},
        Media::{
            Audio::Endpoints::IAudioEndpointVolume,
            Audio::{
                AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY, AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_E_DEVICE_INVALIDATED,
                AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                AUDCLNT_STREAMOPTIONS_RAW, AudioCategory_Other, AudioClientProperties, DEVICE_STATE_ACTIVE,
                IAudioCaptureClient, IAudioClient2, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator, WAVEFORMATEX,
                WAVEFORMATEXTENSIBLE, WAVEFORMATEXTENSIBLE_0, eCapture, eConsole,
            },
            KernelStreaming::WAVE_FORMAT_EXTENSIBLE,
            Multimedia::{KSDATAFORMAT_SUBTYPE_IEEE_FLOAT, WAVE_FORMAT_IEEE_FLOAT},
        },
        System::{
            Com::{
                CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize,
                STGM_READ,
                StructuredStorage::{PROPVARIANT, PropVariantClear},
            },
            Variant::{VT_BOOL, VT_LPWSTR},
        },
        UI::Shell::PropertiesSystem::IPropertyStore,
    },
    core::{Error as WinError, GUID, HSTRING},
};

/// Captures run at this rate. Windows converts to it if the device is set to another.
const RATE: u32 = 48_000;
/// Shared-mode buffer in 100 ns units (200 ms), so a 10 ms poll never misses audio.
const BUFFER: i64 = 2_000_000;
const POLL: Duration = Duration::from_millis(10);
const SILENCE: Duration = Duration::from_secs(2);
/// Gain change that counts as "changed since open".
const GAIN_TOL: f32 = 0.001;

/// Not in the enabled `windows` features, so defined here.
const PKEY_RAW_SUPPORTED: PROPERTYKEY =
    PROPERTYKEY { fmtid: GUID::from_u128(0x8943b373_388c_4395_b557_bc6dbaffafdb), pid: 2 };

#[derive(Clone, Debug, PartialEq)]
pub struct Mic {
    /// WASAPI endpoint id.
    pub id: String,
    pub name: String,
    pub default: bool,
    /// The endpoint says it can deliver unprocessed audio.
    pub raw: bool,
    /// Why this mic must not be used, for the user. Bluetooth, virtual, loopback.
    pub refuse: Option<String>,
}

/// Active capture endpoints, usable ones first.
pub fn list() -> Res<Vec<Mic>> {
    let _com = Com::init()?;
    let en = enumerator()?;
    let default = default_id(&en);
    let devs = unsafe { en.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE) }
        .map_err(|_| "Could not list microphones.".to_string())?;
    let n = unsafe { devs.GetCount() }.map_err(|_| "Could not list microphones.".to_string())?;
    // A broken endpoint is skipped so it cannot hide the others.
    let mut mics: Vec<Mic> = (0..n)
        .filter_map(|i| {
            let dev = unsafe { devs.Item(i) }.ok()?;
            describe(&dev, default.as_deref()).ok()
        })
        .collect();
    order(&mut mics);
    Ok(mics)
}

/// Owns COM for this thread. Declared last in `Capture` so the COM objects are released first.
struct Com(bool);

impl Com {
    fn init() -> Res<Self> {
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        // Already initialised in another mode: COM still works, and we must not uninit it.
        if hr == RPC_E_CHANGED_MODE {
            return Ok(Com(false));
        }
        hr.ok().map_err(|e| format!("Could not start audio ({e})."))?;
        Ok(Com(true))
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() }
        }
    }
}

pub struct Capture {
    client: IAudioClient2,
    cap: IAudioCaptureClient,
    vol: IAudioEndpointVolume,
    raw: bool,
    channels: usize,
    /// Master gain at open. A change invalidates the run.
    gain: f32,
    _com: Com,
}

impl Capture {
    /// Raw mode if the mic has it, else shared default. See `raw`.
    pub fn open(id: &str) -> Res<Self> {
        let com = Com::init()?;
        let en = enumerator()?;
        let dev = unsafe { en.GetDevice(&HSTRING::from(id)) }
            .map_err(|_| "That microphone is no longer available.".to_string())?;
        let mic = describe(&dev, default_id(&en).as_deref())?;
        if let Some(why) = mic.refuse {
            return Err(why);
        }
        // Raw is tried first. If Windows refuses it, fall back to a fresh client in shared mode.
        let raw_try = if mic.raw { start_client(&dev, true).ok() } else { None };
        let (client, channels, raw) = match raw_try {
            Some((c, ch)) => (c, ch, true),
            None => {
                let (c, ch) = start_client(&dev, false)?;
                (c, ch, false)
            }
        };
        let cap: IAudioCaptureClient = unsafe { client.GetService() }.map_err(lost)?;
        let vol: IAudioEndpointVolume = unsafe { dev.Activate(CLSCTX_ALL, None) }
            .map_err(|_| "Could not read the microphone volume.".to_string())?;
        let gain = unsafe { vol.GetMasterVolumeLevelScalar() }.map_err(lost)?;
        Ok(Capture { client, cap, vol, raw, channels, gain, _com: com })
    }

    /// False: Windows may be processing the sound, warn the user.
    pub fn raw(&self) -> bool {
        self.raw
    }

    /// 48 kHz mono, -1..1, only sound from after this call. Fails if samples were lost, or if the mic
    /// vanished, was muted, or its gain changed since `open`.
    pub fn record(&mut self, seconds: f32) -> Res<Vec<f32>> {
        let want = (seconds * RATE as f32).round() as usize;
        self.check()?;
        unsafe {
            // Stop then Reset throws away anything captured before this call.
            self.client.Stop().map_err(lost)?;
            self.client.Reset().map_err(lost)?;
            self.client.Start().map_err(lost)?;
        }
        let out = self.collect(want, false);
        // Stop on every path so the mic is not left open after an error.
        unsafe {
            let _ = self.client.Stop();
        }
        out
    }

    /// Gives `each` pieces of `n` samples until it returns false. Sound may be missing between and within them.
    pub fn stream(&mut self, n: usize, mut each: impl FnMut(&[f32]) -> bool) -> Res<()> {
        unsafe { self.client.Start() }.map_err(lost)?;
        let done = loop {
            match self.collect(n, true) {
                Ok(s) if each(&s) => {}
                r => break r.map(drop),
            }
        };
        unsafe {
            let _ = self.client.Stop();
        }
        done
    }

    /// `gaps`: lost samples are no error.
    fn collect(&self, want: usize, gaps: bool) -> Res<Vec<f32>> {
        let mut out = Vec::with_capacity(want);
        let mut first = true;
        let mut last = Instant::now();
        while out.len() < want {
            self.check()?;
            let mut got = false;
            loop {
                let n = unsafe { self.cap.GetNextPacketSize() }.map_err(lost)?;
                if n == 0 {
                    break;
                }
                self.packet(&mut out, &mut first)?;
                first |= gaps;
                got = true;
            }
            if got {
                last = Instant::now();
            } else if last.elapsed() > SILENCE {
                return Err("No sound from the microphone for 2 seconds.".into());
            } else {
                sleep(POLL);
            }
        }
        out.truncate(want);
        Ok(out)
    }

    /// Reads one packet and always releases its buffer, even on error.
    fn packet(&self, out: &mut Vec<f32>, first: &mut bool) -> Res<()> {
        let mut data = null_mut::<u8>();
        let mut frames = 0u32;
        let mut flags = 0u32;
        unsafe { self.cap.GetBuffer(&mut data, &mut frames, &mut flags, None, None) }.map_err(lost)?;
        let kept = self.keep(data, frames, flags, out, first);
        let released = unsafe { self.cap.ReleaseBuffer(frames) }.map_err(lost);
        kept.and(released)
    }

    fn keep(&self, data: *const u8, frames: u32, flags: u32, out: &mut Vec<f32>, first: &mut bool) -> Res<()> {
        let discontinuous = (flags & AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.0 as u32) != 0;
        // The first packet after Start may carry the flag harmlessly. Later ones mean lost samples.
        if discontinuous && !*first {
            return Err("Samples were lost. Try again.".into());
        }
        *first = false;
        if (flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0 {
            // Silent packets carry no valid data, so write zeros.
            out.resize(out.len() + frames as usize, 0.0);
        } else if frames > 0 {
            // SAFETY: GetBuffer gave `frames` interleaved f32 frames of `channels` samples.
            let s = unsafe { std::slice::from_raw_parts(data as *const f32, frames as usize * self.channels) };
            to_mono(out, s, self.channels);
        }
        Ok(())
    }

    /// Fails if the mic was muted or its gain moved since `open`.
    fn check(&self) -> Res<()> {
        if unsafe { self.vol.GetMute() }.map_err(lost)?.as_bool() {
            return Err("The microphone is muted.".into());
        }
        let now = unsafe { self.vol.GetMasterVolumeLevelScalar() }.map_err(lost)?;
        if (now - self.gain).abs() > GAIN_TOL {
            return Err("The microphone volume was changed. Start again.".into());
        }
        Ok(())
    }
}

/// Why a mic must not be used, or None. Pure so it can be tested.
fn refuse_reason(name: &str, enumerator: &str) -> Option<String> {
    // Bluetooth endpoints come from BTHENUM, BTHHFENUM or BTHLEDEVICE.
    if enumerator.to_ascii_uppercase().starts_with("BTH") {
        return Some("Bluetooth mics are not supported. Use a USB or built-in mic.".into());
    }
    const VIRTUAL: [&str; 6] =
        ["Steam Streaming", "NVIDIA Broadcast", "Virtual", "VB-Audio", "Voicemeeter", "Stereo Mix"];
    let lower = name.to_lowercase();
    if VIRTUAL.iter().any(|v| lower.contains(&v.to_lowercase())) {
        return Some(format!("\"{name}\" is a virtual mic. Use a real microphone."));
    }
    None
}

/// Usable first, then the default, then raw. Stable, so equal mics keep their order.
fn order(mics: &mut [Mic]) {
    mics.sort_by_key(|m| (m.refuse.is_some(), !m.default, !m.raw));
}

/// Averages interleaved frames to mono, so every channel's sound counts.
fn to_mono(out: &mut Vec<f32>, interleaved: &[f32], channels: usize) {
    out.extend(interleaved.chunks_exact(channels).map(|f| f.iter().sum::<f32>() / channels as f32));
}

/// Short message for the user. Device loss gets its own text.
fn lost(e: WinError) -> String {
    if e.code() == AUDCLNT_E_DEVICE_INVALIDATED {
        "The microphone was unplugged or disabled.".into()
    } else {
        format!("The microphone stopped working (0x{:08X}).", e.code().0 as u32)
    }
}

fn enumerator() -> Res<IMMDeviceEnumerator> {
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
        .map_err(|_| "Audio is not available on this PC.".to_string())
}

fn default_id(en: &IMMDeviceEnumerator) -> Option<String> {
    let dev = unsafe { en.GetDefaultAudioEndpoint(eCapture, eConsole) }.ok()?;
    device_id(&dev).ok()
}

fn device_id(dev: &IMMDevice) -> Res<String> {
    unsafe {
        let p = dev.GetId().map_err(|_| "Could not read a microphone id.".to_string())?;
        let s = p.to_string();
        // GetId allocates; the caller frees it.
        CoTaskMemFree(Some(p.as_ptr() as *const core::ffi::c_void));
        s.map_err(|_| "Bad microphone id.".to_string())
    }
}

fn describe(dev: &IMMDevice, default: Option<&str>) -> Res<Mic> {
    let id = device_id(dev)?;
    let store: IPropertyStore = unsafe { dev.OpenPropertyStore(STGM_READ) }
        .map_err(|_| "Could not read the microphone properties.".to_string())?;
    let name = prop_str(&store, &PKEY_Device_FriendlyName).unwrap_or_else(|| "Unnamed microphone".into());
    let enumerator = prop_str(&store, &PKEY_Device_EnumeratorName).unwrap_or_default();
    Ok(Mic {
        default: default == Some(id.as_str()),
        raw: prop_bool(&store, &PKEY_RAW_SUPPORTED),
        refuse: refuse_reason(&name, &enumerator),
        id,
        name,
    })
}

/// String property. GetValue returns an owned PROPVARIANT, so it is cleared here.
fn prop_str(store: &IPropertyStore, key: &PROPERTYKEY) -> Option<String> {
    unsafe {
        let mut pv: PROPVARIANT = store.GetValue(key).ok()?;
        let inner = &pv.Anonymous.Anonymous;
        let s = if inner.vt == VT_LPWSTR { inner.Anonymous.pwszVal.to_string().ok() } else { None };
        let _ = PropVariantClear(&mut pv);
        s
    }
}

fn prop_bool(store: &IPropertyStore, key: &PROPERTYKEY) -> bool {
    unsafe {
        let Ok(mut pv) = store.GetValue(key) else { return false };
        let inner = &pv.Anonymous.Anonymous;
        let yes = inner.vt == VT_BOOL && inner.Anonymous.boolVal == VARIANT_TRUE;
        let _ = PropVariantClear(&mut pv);
        yes
    }
}

/// Opens a shared-mode client, with raw requested if `raw`. Returns it with the channel count.
fn start_client(dev: &IMMDevice, raw: bool) -> Res<(IAudioClient2, usize)> {
    let client: IAudioClient2 =
        unsafe { dev.Activate(CLSCTX_ALL, None) }.map_err(|_| "Could not open the microphone.".to_string())?;
    if raw {
        // Must be set before Initialize.
        let props = AudioClientProperties {
            cbSize: size_of::<AudioClientProperties>() as u32,
            bIsOffload: false.into(),
            eCategory: AudioCategory_Other,
            Options: AUDCLNT_STREAMOPTIONS_RAW,
        };
        unsafe { client.SetClientProperties(&props) }.map_err(|e| format!("raw mode refused ({e})"))?;
    }
    let mix = Owned(unsafe { client.GetMixFormat() }.map_err(|_| "Could not read the microphone format.".to_string())?);
    let m = mix.0;
    let (channels, mix_is_float_48k, mask) = unsafe {
        let ch = (*m).nChannels as usize;
        let ext = (*m).wFormatTag as u32 == WAVE_FORMAT_EXTENSIBLE;
        let sub = if ext { (*(m as *const WAVEFORMATEXTENSIBLE)).SubFormat } else { GUID::zeroed() };
        let float = (*m).wFormatTag as u32 == WAVE_FORMAT_IEEE_FLOAT || sub == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT;
        let mask = if ext { (*(m as *const WAVEFORMATEXTENSIBLE)).dwChannelMask } else { 0 };
        (ch, float && (*m).nSamplesPerSec == RATE && (*m).wBitsPerSample == 32, mask)
    };
    // Our own 48 kHz float format, used only when the mix format is not already that.
    let want = WAVEFORMATEXTENSIBLE {
        Format: WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_EXTENSIBLE as u16,
            nChannels: channels as u16,
            nSamplesPerSec: RATE,
            nAvgBytesPerSec: RATE * channels as u32 * 4,
            nBlockAlign: channels as u16 * 4,
            wBitsPerSample: 32,
            cbSize: 22,
        },
        Samples: WAVEFORMATEXTENSIBLE_0 { wValidBitsPerSample: 32 },
        dwChannelMask: mask,
        SubFormat: KSDATAFORMAT_SUBTYPE_IEEE_FLOAT,
    };
    let (fmt, flags) = if mix_is_float_48k {
        (m as *const WAVEFORMATEX, 0)
    } else {
        (
            &want.Format as *const WAVEFORMATEX,
            AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
        )
    };
    unsafe { client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, BUFFER, 0, fmt, None) }
        .map_err(|e| format!("could not start the microphone ({e})"))?;
    Ok((client, channels))
}

/// The mix format from GetMixFormat. Freed with CoTaskMemFree.
struct Owned(*mut WAVEFORMATEX);

impl Drop for Owned {
    fn drop(&mut self) {
        unsafe { CoTaskMemFree(Some(self.0 as *const core::ffi::c_void)) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mic(name: &str, refused: bool, default: bool, raw: bool) -> Mic {
        Mic { id: name.into(), name: name.into(), default, raw, refuse: refused.then(|| "no".into()) }
    }

    #[test]
    fn refuses_bluetooth_and_virtual_mics() {
        assert!(refuse_reason("Headset", "BTHHFENUM").is_some());
        assert!(refuse_reason("Headset", "bthenum").is_some());
        assert!(refuse_reason("Steam Streaming Microphone", "USB").is_some());
        assert!(refuse_reason("NVIDIA Broadcast", "USB").is_some());
        assert!(refuse_reason("Microphone (USB Audio)", "USB").is_none());
    }

    #[test]
    fn averages_channels_to_mono() {
        let mut out = Vec::new();
        to_mono(&mut out, &[1.0, 0.0, -1.0, 0.5], 2);
        assert_eq!(out, [0.5, -0.25]);
    }

    #[test]
    fn sorts_usable_then_default_then_raw() {
        let mut mics = vec![
            mic("refused", true, true, true),
            mic("plain", false, false, false),
            mic("raw", false, false, true),
            mic("default", false, true, false),
        ];
        order(&mut mics);
        let names: Vec<_> = mics.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, ["default", "raw", "plain", "refused"]);
    }

    #[test]
    fn list_works_on_this_pc() {
        list().unwrap();
    }

    /// Spike S4: `cargo test hears_the_room -- --ignored --nocapture`
    #[test]
    #[ignore = "needs a microphone"]
    fn hears_the_room() {
        use crate::dsp;
        let mics = list().unwrap();
        for m in &mics {
            println!("{m:?}");
        }
        let mut cap = Capture::open(&mics[0].id).unwrap();
        println!("{}: raw {}, channels {}, gain {:.2}", mics[0].name, cap.raw(), cap.channels, cap.gain);
        for _ in 0..3 {
            let s = cap.record(6.0).unwrap();
            let peak = s.iter().fold(0.0f32, |m, x| m.max(x.abs()));
            let spec = dsp::Spectrum::of(&s);
            let secs = dsp::per_second(&s);
            println!(
                "level {:.1} dB, peak {peak:.5}, clipped {}, per second {secs:.1?}",
                spec.level(),
                dsp::clipped(&s)
            );
            println!("  tones {:.1?}", spec.tones());
            assert!(peak > 0.0, "only digital silence");
        }
    }
}
