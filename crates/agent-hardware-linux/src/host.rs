//! Host settings on Linux ([`LinuxHost`]): the sound server's default sink and source
//! ([`PulseSettings`]), and where displays go, through whichever compositor family the session
//! has ([`crate::displays`]).
//!
//! The defaults go through `pactl`, as the `pulse` backend already speaks to the sound server.
//! PipeWire (through pipewire-pulse) takes `set-default-sink` as the user's own choice, which
//! WirePlumber keeps, so it behaves as PulseAudio does. The sound server has one default per
//! direction, the [`AudioRole::Console`] role here. `pactl` translates its labels, so it runs
//! in the C locale for the lines parsed here.

use crate::displays;
use agent_hardware_core::{
    Arrangement, AudioDirection, AudioEndpoint, AudioRole, DisplaySettingStatus, Error, ErrorCode,
    HostDisplay, HostSettingStatus, HostSettings, Result,
};
use std::process::{Command, Stdio};

/// This machine's host settings: audio defaults through the sound server, displays through
/// the compositor.
pub struct LinuxHost;

impl HostSettings for LinuxHost {
    fn audio_status(&self) -> HostSettingStatus {
        PulseSettings.audio_status()
    }

    fn roles(&self, direction: AudioDirection) -> &'static [AudioRole] {
        PulseSettings.roles(direction)
    }

    fn endpoints(&self) -> Result<Vec<AudioEndpoint>> {
        PulseSettings.endpoints()
    }

    fn default_endpoint(
        &self,
        direction: AudioDirection,
        role: AudioRole,
    ) -> Result<Option<String>> {
        PulseSettings.default_endpoint(direction, role)
    }

    fn set_default_endpoint(
        &self,
        direction: AudioDirection,
        role: AudioRole,
        endpoint: &str,
    ) -> Result<()> {
        PulseSettings.set_default_endpoint(direction, role, endpoint)
    }

    fn endpoint_of_usb(&self, direction: AudioDirection, serial: &str) -> Option<String> {
        PulseSettings.endpoint_of_usb(direction, serial)
    }

    fn exists(&self, direction: AudioDirection, endpoint: &str) -> bool {
        PulseSettings.exists(direction, endpoint)
    }

    fn display_status(&self) -> DisplaySettingStatus {
        match displays::probe() {
            Ok(family) => displays::status(family),
            Err(reason) => DisplaySettingStatus::none(&reason),
        }
    }

    fn displays(&self, with_modes: &[String]) -> Result<Vec<HostDisplay>> {
        displays::displays(with_modes)
    }

    fn display_of_usb(&self, serial: &str) -> Option<String> {
        displays::display_of_usb(serial)
    }

    fn choose_compositor(&self, name: &str) -> Result<()> {
        displays::choose(name)
    }

    fn arrange(&self, arrangement: &Arrangement) -> Result<()> {
        displays::arrange(arrangement)
    }
}

const FIX: &str = "run PipeWire with pipewire-pulse (or PulseAudio), and install pactl: \
                   `sudo agent-hardware install pulse` (pulseaudio-utils, or your distribution's equivalent)";

pub struct PulseSettings;

fn pactl(args: &[&str]) -> std::result::Result<String, String> {
    let out = Command::new("pactl")
        .args(args)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("running pactl: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "pactl {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn failed(why: String) -> Error {
    Error::new(ErrorCode::BackendUnavailable, why).with_fix(FIX)
}

/// The noun `pactl` uses for a direction's nodes.
fn noun(direction: AudioDirection) -> &'static str {
    match direction {
        AudioDirection::Input => "source",
        AudioDirection::Output => "sink",
    }
}

/// One node in `pactl list sinks|sources`: its name, description and property lines.
#[derive(Debug, Default, PartialEq)]
struct Node {
    name: String,
    description: String,
    properties: Vec<(String, String)>,
}

/// Parse `pactl list sinks|sources` (C locale): blocks headed `Sink #N` / `Source #N`, with
/// tab-indented `Name:` and `Description:` lines and a `Properties:` section of
/// `key = "value"` lines indented one tab deeper.
fn parse_nodes(listing: &str) -> Vec<Node> {
    let mut nodes = Vec::new();
    let mut node: Option<Node> = None;
    let mut in_properties = false;
    for line in listing.lines() {
        if line.starts_with("Sink #") || line.starts_with("Source #") {
            nodes.extend(node.take());
            node = Some(Node::default());
            in_properties = false;
            continue;
        }
        let Some(n) = node.as_mut() else { continue };
        if let Some(rest) = line.strip_prefix("\t\t") {
            if in_properties {
                if let Some((key, value)) = rest.split_once(" = ") {
                    n.properties.push((
                        key.trim().to_string(),
                        value.trim().trim_matches('"').to_string(),
                    ));
                }
            }
        } else if let Some(rest) = line.strip_prefix('\t') {
            in_properties = rest.starts_with("Properties:");
            if let Some(v) = rest.strip_prefix("Name: ") {
                n.name = v.trim().to_string();
            } else if let Some(v) = rest.strip_prefix("Description: ") {
                n.description = v.trim().to_string();
            }
        }
    }
    nodes.extend(node);
    // A sink's monitor is listed as a source, but it is the sink, not a microphone.
    nodes.retain(|n| !n.name.is_empty() && !n.name.ends_with(".monitor"));
    nodes
}

fn nodes(direction: AudioDirection) -> Result<Vec<Node>> {
    pactl(&["list", &format!("{}s", noun(direction))])
        .map(|l| parse_nodes(&l))
        .map_err(failed)
}

/// `Default Sink: name` and `Default Source: name` in `pactl info` (C locale).
fn parse_default(info: &str, direction: AudioDirection) -> Option<String> {
    let label = match direction {
        AudioDirection::Input => "Default Source: ",
        AudioDirection::Output => "Default Sink: ",
    };
    info.lines()
        .find_map(|l| l.strip_prefix(label))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && s != "(null)")
}

/// The node of a USB device: the server names its card's nodes after udev's `ID_SERIAL`
/// (`device.serial`), which ends in the device's serial.
fn usb_node<'a>(nodes: &'a [Node], serial: &str) -> Option<&'a Node> {
    nodes.iter().find(|n| {
        n.properties
            .iter()
            .any(|(k, v)| k == "device.serial" && v.ends_with(serial))
    })
}

impl HostSettings for PulseSettings {
    fn audio_status(&self) -> HostSettingStatus {
        let reason = match pactl(&["info"]) {
            Ok(_) => None,
            Err(e) if e.starts_with("running pactl") => {
                Some("pactl is not installed (pulseaudio-utils)".to_string())
            }
            Err(_) => Some(
                "no sound server answers (PipeWire's pipewire-pulse or PulseAudio)".to_string(),
            ),
        };
        HostSettingStatus {
            via: "pulse",
            available: reason.is_none(),
            input_roles: vec![AudioRole::Console],
            output_roles: vec![AudioRole::Console],
            fix: reason.is_some().then(|| FIX.to_string()),
            reason,
        }
    }

    fn roles(&self, _direction: AudioDirection) -> &'static [AudioRole] {
        &[AudioRole::Console]
    }

    fn endpoints(&self) -> Result<Vec<AudioEndpoint>> {
        let info = pactl(&["info"]).map_err(failed)?;
        let mut all = Vec::new();
        for direction in [AudioDirection::Input, AudioDirection::Output] {
            let default = parse_default(&info, direction);
            for n in nodes(direction)? {
                let default_for = if default.as_deref() == Some(n.name.as_str()) {
                    vec![AudioRole::Console]
                } else {
                    Vec::new()
                };
                all.push(AudioEndpoint {
                    name: if n.description.is_empty() {
                        n.name.clone()
                    } else {
                        n.description
                    },
                    id: n.name,
                    direction,
                    default_for,
                });
            }
        }
        Ok(all)
    }

    fn default_endpoint(
        &self,
        direction: AudioDirection,
        role: AudioRole,
    ) -> Result<Option<String>> {
        match role {
            AudioRole::Console => Ok(parse_default(&pactl(&["info"]).map_err(failed)?, direction)),
            AudioRole::Multimedia | AudioRole::Communications | AudioRole::Alerts => Ok(None),
        }
    }

    fn set_default_endpoint(
        &self,
        direction: AudioDirection,
        role: AudioRole,
        endpoint: &str,
    ) -> Result<()> {
        match role {
            AudioRole::Console => pactl(&[&format!("set-default-{}", noun(direction)), endpoint])
                .map(|_| ())
                .map_err(failed),
            AudioRole::Multimedia | AudioRole::Communications | AudioRole::Alerts => {
                Err(Error::new(
                    ErrorCode::Unsupported,
                    format!("the sound server has no {} role", role.name()),
                ))
            }
        }
    }

    fn endpoint_of_usb(&self, direction: AudioDirection, serial: &str) -> Option<String> {
        usb_node(&nodes(direction).ok()?, serial).map(|n| n.name.clone())
    }

    fn exists(&self, direction: AudioDirection, endpoint: &str) -> bool {
        pactl(&["list", "short", &format!("{}s", noun(direction))]).is_ok_and(|l| {
            l.lines()
                .any(|line| line.split('\t').nth(1) == Some(endpoint))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Trimmed from PipeWire 1.0's pipewire-pulse.
    const SOURCES: &str = "Source #52\n\
        \tState: SUSPENDED\n\
        \tName: alsa_output.usb-agent-hardware_Speaker-00.analog-stereo.monitor\n\
        \tDescription: Monitor of agent-hardware Speaker\n\
        \tProperties:\n\
        \t\tdevice.class = \"monitor\"\n\
        Source #53\n\
        \tState: SUSPENDED\n\
        \tName: alsa_input.usb-agent-hardware_agent-hardware_Microphone_AH1a2b-mic1-00.mono-fallback\n\
        \tDescription: agent-hardware Microphone Mono\n\
        \tDriver: PipeWire\n\
        \tProperties:\n\
        \t\tdevice.serial = \"agent-hardware_agent-hardware_Microphone_AH1a2b-mic1\"\n\
        \t\tnode.name = \"alsa_input.usb-agent-hardware_agent-hardware_Microphone_AH1a2b-mic1-00.mono-fallback\"\n\
        \tFormats:\n\
        \t\tpcm\n\
        Source #60\n\
        \tName: agent-hardware.AH1a2b-mic2\n\
        \tDescription: agent-hardware Microphone\n";

    #[test]
    fn lists_sources_without_monitors() {
        let nodes = parse_nodes(SOURCES);
        assert_eq!(nodes.len(), 2);
        assert_eq!(nodes[0].description, "agent-hardware Microphone Mono");
        assert_eq!(nodes[1].name, "agent-hardware.AH1a2b-mic2");
        assert!(nodes[1].properties.is_empty());
    }

    #[test]
    fn finds_a_usb_device_by_its_serial() {
        let nodes = parse_nodes(SOURCES);
        assert_eq!(
            usb_node(&nodes, "AH1a2b-mic1").map(|n| n.name.as_str()),
            Some(nodes[0].name.as_str())
        );
        assert!(
            usb_node(&nodes, "AH1a2b-mic").is_none(),
            "a prefix of the serial is another device"
        );
        assert!(
            usb_node(&nodes, "AH1a2b-mic2").is_none(),
            "a node with no device.serial is no USB device"
        );
    }

    #[test]
    fn reads_the_defaults() {
        let info = "Server Name: PulseAudio (on PipeWire 1.0.5)\nDefault Sink: alsa_output.pci.analog-stereo\nDefault Source: (null)\n";
        assert_eq!(
            parse_default(info, AudioDirection::Output).as_deref(),
            Some("alsa_output.pci.analog-stereo")
        );
        assert_eq!(parse_default(info, AudioDirection::Input), None);
    }
}
