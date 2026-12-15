//! A BLE peripheral: no backend makes it, because it is not attached to the computer. It is on
//! the air, in range of one of the session's Bluetooth adapters, whose controller reports it to
//! the host's scans. Unplugging it takes it out of range.

use agent_hardware_core::{BleCommand, Device, Error, GattSpec, InputEvent, Peripheral, Radio, Result, State, PRESETS};
use serde_json::{json, Value};
use std::sync::Arc;

/// The preset a peripheral gets without `--gatt`.
pub const DEFAULT_GATT: &str = "heart-rate";

pub struct BleDevice {
    id: String,
    radio: Arc<dyn Radio>,
    details: Value,
}

impl BleDevice {
    /// Put `peripheral` in range of `radio`, the radio of adapter `adapter`.
    pub fn plug(id: &str, adapter: &str, radio: Arc<dyn Radio>, peripheral: Peripheral) -> Result<Self> {
        let mut details = peripheral.details();
        details["adapter"] = json!(adapter);
        radio.add(id, peripheral)?;
        Ok(BleDevice { id: id.to_string(), radio, details })
    }
}

impl Device for BleDevice {
    fn send(&self, _event: &InputEvent, _state: &State) -> Result<()> {
        Err(Error::internal("a BLE peripheral takes no input events"))
    }

    fn details(&self) -> Value {
        self.details.clone()
    }

    fn observed(&self) -> Value {
        self.radio.observed(&self.id).unwrap_or(Value::Null)
    }

    fn ble(&self, command: &BleCommand) -> Result<Value> {
        self.radio.command(&self.id, command)
    }

    fn unplug(&self) -> Result<()> {
        self.radio.remove(&self.id);
        Ok(())
    }
}

/// The GATT definition `--gatt` names: a preset, or an absolute path to a JSON file.
pub async fn gatt(choice: Option<String>) -> Result<GattSpec> {
    let choice = choice.unwrap_or_else(|| DEFAULT_GATT.to_string());
    if let Some(spec) = GattSpec::preset(&choice) {
        return Ok(spec);
    }
    let path = std::path::PathBuf::from(&choice);
    if !path.is_absolute() {
        return Err(Error::invalid(format!("'{choice}' is not a preset ({}) or a path to a JSON file", PRESETS.join(", "))));
    }
    if !path.is_file() {
        return Err(Error::invalid(format!("no file at {}", path.display())));
    }
    let read = path.clone();
    let text = tokio::task::spawn_blocking(move || std::fs::read_to_string(&read))
        .await
        .map_err(|e| Error::internal(format!("read task failed: {e}")))?
        .map_err(|e| Error::from_io(&format!("reading {}", path.display()), &e))?;
    GattSpec::parse(&text, &path.display().to_string())
}
