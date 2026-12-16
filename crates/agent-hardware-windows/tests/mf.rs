//! The Media Foundation virtual camera, through the backend.
//!
//! Without the one-time elevated registration (`agent-hardware setup`, which runs
//! `crates\agent-hardware-mfcam\register.ps1`)
//! the backend must say it is unavailable, why, and what to run, and refuse to plug with the
//! same fix. With it, a camera is plugged and checked end to end through the Frame Server:
//! Media Foundation lists it by name, a source reader opened on its symbolic link (which
//! goes through the Frame Server and our DLL in its session 0 process) receives the fed
//! color at the plugged size, and the backend sees the stream; after unplug it is gone.
//!
//! The in-process test of the source itself, which needs no registration, is
//! `agent-hardware-mfcam`'s `tests/source.rs`.
#![cfg(windows)]

use std::time::{Duration, Instant};

use agent_hardware_core::{
    yuv, Backend, CardSpec, DeviceKind, DisplayMode, ErrorCode, GamepadModel, KeySpec, Pattern,
    PlugSpec, Via, VideoFormat,
};
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, COINIT_MULTITHREADED};

const STREAM: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;

fn backend() -> Box<dyn Backend> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let all = agent_hardware_windows::backends(rt.handle().clone());
    all.into_iter()
        .find(|b| b.via() == Via::Mf)
        .expect("the mf backend")
}

fn spec() -> PlugSpec {
    PlugSpec {
        id: "cam1".into(),
        kind: DeviceKind::Camera,
        name: format!("agent-hardware Test Camera {}", std::process::id()),
        vendor_id: 0x1209,
        product_id: 0x0003,
        serial: format!("AH{}-cam1", std::process::id()),
        video: VideoFormat {
            width: 320,
            height: 240,
            fps: 15,
        },
        disk: None,
        key: KeySpec::default(),
        card: CardSpec::default(),
        display: DisplayMode::default(),
        model: GamepadModel::Generic,
        absolute: false,
        battery: false,
        ports: 1,
        scanner: false,
        network: agent_hardware_core::NetworkSpec::default(),
    }
}

#[test]
fn unregistered_says_why_and_how_or_registered_streams_through_the_frame_server() {
    let mf = backend();
    let status = mf.status();
    assert_eq!(status.kinds, vec![DeviceKind::Camera]);
    if !status.available {
        let reason = status.reason.clone().expect("a reason");
        eprintln!("mf unavailable here ({reason}); checking the refusal only");
        if reason.contains("registered") || reason.contains("register") {
            assert!(
                status
                    .fix
                    .as_deref()
                    .is_some_and(|f| f.contains("agent-hardware setup")),
                "{status:?}"
            );
        }
        let err = mf.plug(&spec()).err().expect("plug refuses");
        assert_eq!(err.code, ErrorCode::BackendUnavailable);
        return;
    }
    end_to_end(mf.as_ref());
}

fn end_to_end(mf: &dyn Backend) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        MFStartup(MF_VERSION, MFSTARTUP_FULL).unwrap();
    }
    let spec = spec();
    let camera = mf.plug(&spec).unwrap();
    let red = [255, 0, 0];
    camera.video().unwrap().show_pattern(Pattern::Color(red));
    let details = camera.details();
    eprintln!("plugged: {details}");
    let link = details["symbolic_link"]
        .as_str()
        .expect("Start reports the symbolic link")
        .to_string();

    let names = video_devices();
    assert!(
        names.iter().any(|(name, _)| name.starts_with(&spec.name)),
        "not listed: {names:?}"
    );

    let reader = unsafe { open(&link) };
    let [y, u, v] = yuv(red);
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let (frame, subtype) = unsafe { read(&reader) };
        // NV12 or YUY2, whichever the pipeline chose: check the first pixel's luma and chroma.
        let (fy, fu, fv) = if subtype == MFVideoFormat_NV12 {
            let luma = 320 * 240;
            (frame[0], frame[luma], frame[luma + 1])
        } else {
            (frame[0], frame[1], frame[3])
        };
        if (fy, fu, fv) == (y, u, v) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "never saw the fed color; last {:?}",
            (fy, fu, fv)
        );
    }
    let seen = camera.observed();
    eprintln!("observed: {seen}");
    assert_eq!(seen["streaming"], true);
    assert!(seen["frames_delivered"].as_u64().unwrap() > 0);
    drop(reader);

    camera.unplug().unwrap();
    std::thread::sleep(Duration::from_millis(500));
    assert!(
        !video_devices().iter().any(|(_, l)| *l == link),
        "still listed after unplug"
    );
}

/// Media Foundation's video capture devices: (friendly name, symbolic link).
fn video_devices() -> Vec<(String, String)> {
    unsafe {
        let mut attributes = None;
        MFCreateAttributes(&mut attributes, 1).unwrap();
        let attributes = attributes.unwrap();
        attributes
            .SetGUID(
                &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
                &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
            )
            .unwrap();
        let mut list = std::ptr::null_mut();
        let mut count = 0u32;
        MFEnumDeviceSources(&attributes, &mut list, &mut count).unwrap();
        let mut out = Vec::new();
        for i in 0..count as usize {
            if let Some(activate) = (*list.add(i)).take() {
                out.push((
                    string(&activate, &MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME),
                    string(
                        &activate,
                        &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK,
                    ),
                ));
            }
        }
        CoTaskMemFree(Some(list as *const _));
        out
    }
}

unsafe fn string(attributes: &IMFActivate, key: &windows::core::GUID) -> String {
    let mut text = PWSTR::null();
    let mut len = 0u32;
    if attributes
        .GetAllocatedString(key, &mut text, &mut len)
        .is_err()
    {
        return String::new();
    }
    let out = text.to_string().unwrap_or_default();
    CoTaskMemFree(Some(text.0 as *const _));
    out
}

/// A source reader on the camera, as an app opens it: by symbolic link, through the Frame
/// Server, with MF's converters allowed.
unsafe fn open(link: &str) -> IMFSourceReader {
    let mut attributes = None;
    MFCreateAttributes(&mut attributes, 2).unwrap();
    let attributes = attributes.unwrap();
    attributes
        .SetGUID(
            &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
            &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
        )
        .unwrap();
    let wide: Vec<u16> = link.encode_utf16().chain(std::iter::once(0)).collect();
    attributes
        .SetString(
            &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK,
            PCWSTR(wide.as_ptr()),
        )
        .unwrap();
    let source = MFCreateDeviceSource(&attributes).unwrap();
    MFCreateSourceReaderFromMediaSource(&source, None).unwrap()
}

unsafe fn read(reader: &IMFSourceReader) -> (Vec<u8>, windows::core::GUID) {
    loop {
        let (mut flags, mut sample) = (0u32, None);
        reader
            .ReadSample(STREAM, 0, None, Some(&mut flags), None, Some(&mut sample))
            .unwrap();
        assert_eq!(flags & MF_SOURCE_READERF_ERROR.0 as u32, 0, "stream error");
        let Some(sample) = sample else { continue };
        let subtype = reader
            .GetCurrentMediaType(STREAM)
            .unwrap()
            .GetGUID(&MF_MT_SUBTYPE)
            .unwrap();
        let buffer = sample.ConvertToContiguousBuffer().unwrap();
        let (mut data, mut len) = (std::ptr::null_mut(), 0u32);
        buffer.Lock(&mut data, None, Some(&mut len)).unwrap();
        let bytes = std::slice::from_raw_parts(data, len as usize).to_vec();
        buffer.Unlock().unwrap();
        return (bytes, subtype);
    }
}
