//! Export one emulated device to USB/IP clients over TCP, as `usbipd` would: for checking the
//! network handshake against a real client (Linux `usbip attach -r <host> -b 1-2`, or
//! usbip-win2) without the daemon.
//!
//! `cargo run -p agent-hardware-usb --example usbip_export -- [<kind>] [<addr>]`, by default
//! a keyboard on 0.0.0.0:3240. A keyboard types "a" once a second once attached.

use agent_hardware_core::{
    CardSpec, DeviceKind, DisplayMode, GamepadModel, InputEvent, Key, KeySpec, PlugSpec, State,
    VideoFormat,
};
use agent_hardware_usb::usbip_net::{self, Export, Handshake};
use agent_hardware_usb::{serve, UsbFunction};
use std::time::Duration;

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let mut args = std::env::args().skip(1);
    let kind = DeviceKind::parse(&args.next().unwrap_or_else(|| "keyboard".into()))
        .map_err(|e| std::io::Error::other(e.message))?;
    let addr = args.next().unwrap_or_else(|| "0.0.0.0:3240".into());
    let spec = PlugSpec {
        id: "x1".into(),
        kind,
        name: format!("agent-hardware {}", kind.name()),
        vendor_id: 0x1209,
        product_id: 0x0001,
        serial: "AHEXPORT1".into(),
        video: VideoFormat::default(),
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
    };
    let (func, speed) = UsbFunction::new(&spec).map_err(|e| std::io::Error::other(e.message))?;
    let export = Export::new(1, 2, speed);
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    eprintln!(
        "exporting a {} as bus id {} on {addr}",
        kind.name(),
        export.busid
    );
    loop {
        let (mut stream, peer) = listener.accept().await?;
        stream.set_nodelay(true)?;
        let handshake = usbip_net::accept(&mut stream, &export, func.function().as_ref()).await;
        eprintln!("{peer}: {handshake:?}");
        if let Ok(Handshake::Imported) = handshake {
            let served = func.function();
            let serving = tokio::spawn(async move { serve(stream, served).await });
            if kind == DeviceKind::Keyboard {
                let mut state = State::new(kind);
                for _ in 0..30 {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    if serving.is_finished() {
                        break;
                    }
                    for down in [true, false] {
                        let e = InputEvent::Key { key: Key::A, down };
                        state.apply(&e).ok();
                        let _ = func.send(&e, &state);
                    }
                    eprintln!(
                        "configured: {}, observed: {}",
                        func.configured(),
                        func.observed()
                    );
                }
            }
            let r = serving.await;
            eprintln!("detached: {r:?}");
            return Ok(());
        }
    }
}
