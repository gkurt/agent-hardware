//! A Bluetooth controller as its host sees it: the Host HciController Interface (Bluetooth Core
//! 5.4, Vol 4 Part E). The host sends commands and gets events back. Every command gets a
//! Command Complete or a Command Status event (§4.4), and one the controller does not know gets
//! "Unknown HCI Command" (§4.5).
//!
//! The controller says it is a Bluetooth 4.2 dual-mode controller with legacy advertising only,
//! so hosts use the 4.2 commands rather than the extended advertising and scanning of 5.0.
//! Its supported-commands bitmap names exactly the commands [`COMMANDS`] lists, and a host
//! sends an optional command only when the bitmap names it. So the list is what decides which
//! commands a host sends at all.
//!
//! The air holds the BLE peripherals in range ([`HciController::add_peripheral`]). While the
//! host scans, each one's advertising comes back as LE Advertising Reports at its advertising
//! interval, and its scan response too when the scan is active. It holds the Classic
//! peripherals too ([`HciController::add_classic`]): an inquiry finds them, and the host pages
//! them into BR/EDR connections and pairs with them (`bredr`).
//!
//! The host connects to a peripheral with LE Create Connection, as the central. The connection
//! is made at the peripheral's next advertising event, and then it stops advertising, as a
//! peripheral with one connection does. ACL data from the host ([`HciController::acl`]) is
//! joined into L2CAP frames for the peripheral, and what it answers comes back as ACL data
//! ([`HciController::take_acl`]).

use super::att::LinkSecurity;
use super::peripheral::{Peripheral, ADVERTISING_INTERVAL_US};
use super::smp::{Addresses, Key};
use super::{address_text, bluetooth_address};
use super::{att, crypto, l2cap, BleCommand};
use crate::{Error, Result};
use serde_json::{json, Value};
use std::collections::VecDeque;

mod bredr;
mod sco;
use bredr::{ClassicInRange, ClassicLink};

/// HCI and LMP version 4.2 (Assigned Numbers §2.1).
const VERSION_4_2: u8 = 0x08;
/// The company identifier the Bluetooth SIG keeps for testing (Assigned Numbers §7): not a
/// real vendor's.
const COMPANY_TESTING: u16 = 0xFFFF;

// Error codes (Vol 1 Part F §1.3).
const SUCCESS: u8 = 0x00;
const UNKNOWN_COMMAND: u8 = 0x01;
const UNKNOWN_CONNECTION: u8 = 0x02;
const PAGE_TIMEOUT: u8 = 0x04;
const AUTHENTICATION_FAILURE: u8 = 0x05;
const PIN_OR_KEY_MISSING: u8 = 0x06;
const CONNECTION_ALREADY_EXISTS: u8 = 0x0B;
const CONNECTION_TIMEOUT: u8 = 0x08;
const REMOTE_USER_TERMINATED: u8 = 0x13;
const LOCAL_HOST_TERMINATED: u8 = 0x16;
const MEMORY_EXCEEDED: u8 = 0x07;
const DISALLOWED: u8 = 0x0C;
const INVALID_PARAMETERS: u8 = 0x12;
const MIC_FAILURE: u8 = 0x3D;

// Events (§7.7).
const EV_INQUIRY_COMPLETE: u8 = 0x01;
const EV_INQUIRY_RESULT: u8 = 0x02;
const EV_CONNECTION_COMPLETE: u8 = 0x03;
const EV_DISCONNECTION_COMPLETE: u8 = 0x05;
const EV_AUTHENTICATION_COMPLETE: u8 = 0x06;
const EV_REMOTE_NAME_COMPLETE: u8 = 0x07;
const EV_ENCRYPTION_CHANGE: u8 = 0x08;
const EV_REMOTE_FEATURES: u8 = 0x0B;
const EV_LINK_KEY_REQUEST: u8 = 0x17;
const EV_LINK_KEY_NOTIFICATION: u8 = 0x18;
const EV_CLOCK_OFFSET: u8 = 0x1C;
const EV_PACKET_TYPE_CHANGED: u8 = 0x1D;
const EV_INQUIRY_RESULT_RSSI: u8 = 0x22;
const EV_QOS_SETUP_COMPLETE: u8 = 0x0D;
const EV_ROLE_CHANGE: u8 = 0x12;
const EV_MODE_CHANGE: u8 = 0x14;
const EV_REMOTE_EXTENDED_FEATURES: u8 = 0x23;
const EV_EXTENDED_INQUIRY_RESULT: u8 = 0x2F;
const EV_SYNCHRONOUS_CONNECTION_COMPLETE: u8 = 0x2C;
const EV_IO_CAPABILITY_REQUEST: u8 = 0x31;
const EV_IO_CAPABILITY_RESPONSE: u8 = 0x32;
const EV_USER_CONFIRMATION_REQUEST: u8 = 0x33;
const EV_USER_PASSKEY_REQUEST: u8 = 0x34;
const EV_SIMPLE_PAIRING_COMPLETE: u8 = 0x36;
const EV_USER_PASSKEY_NOTIFICATION: u8 = 0x3B;
const EV_REMOTE_HOST_FEATURES: u8 = 0x3D;
const EV_REMOTE_VERSION: u8 = 0x0C;
const EV_COMMAND_COMPLETE: u8 = 0x0E;
const EV_COMMAND_STATUS: u8 = 0x0F;
/// Number Of Completed Packets: never masked (§7.3.1, bit 18 is reserved for it).
const EV_COMPLETED_PACKETS: u8 = 0x13;
const EV_KEY_REFRESH_COMPLETE: u8 = 0x30;
const EV_LE_META: u8 = 0x3E;
// LE Meta subevents (§7.7.65).
const LE_CONNECTION_COMPLETE: u8 = 0x01;
const LE_ADVERTISING_REPORT: u8 = 0x02;
const LE_CONNECTION_UPDATE_COMPLETE: u8 = 0x03;
const LE_REMOTE_FEATURES_COMPLETE: u8 = 0x04;
/// The local controller's role in a connection it made: central (§7.7.65.1).
const CENTRAL: u8 = 0x00;
// ACL Packet_Boundary_Flag (§5.4.2): a continuing fragment, and the first fragment of an
// automatically flushable packet, which is what a controller sends.
const PB_CONTINUING: u16 = 0b01;
const PB_FIRST: u16 = 0b10;
/// Connection handles run from 0 to 0x0EFF (§5.4.2).
const MAX_HANDLE: u16 = 0x0EFF;
// Advertising report event types (§7.7.65.2).
const ADV_IND: u8 = 0x00;
const SCAN_RSP: u8 = 0x04;
/// A random device address, in an advertising report or a filter accept list entry.
const RANDOM_ADDRESS: u8 = 0x01;

/// An opcode: the OpCode Group Field in its top six bits, the OpCode Command Field below
/// (§5.4.1).
const fn op(ogf: u16, ocf: u16) -> u16 {
    (ogf << 10) | ocf
}

// Link Control (§7.1).
const INQUIRY: u16 = op(0x01, 0x0001);
const INQUIRY_CANCEL: u16 = op(0x01, 0x0002);
const CREATE_CONNECTION: u16 = op(0x01, 0x0005);
const DISCONNECT: u16 = op(0x01, 0x0006);
const CREATE_CONNECTION_CANCEL: u16 = op(0x01, 0x0008);
const LINK_KEY_REQUEST_REPLY: u16 = op(0x01, 0x000B);
const LINK_KEY_REQUEST_NEGATIVE_REPLY: u16 = op(0x01, 0x000C);
const CHANGE_CONNECTION_PACKET_TYPE: u16 = op(0x01, 0x000F);
const AUTHENTICATION_REQUESTED: u16 = op(0x01, 0x0011);
const SET_CONNECTION_ENCRYPTION: u16 = op(0x01, 0x0013);
const REMOTE_NAME_REQUEST: u16 = op(0x01, 0x0019);
const REMOTE_NAME_REQUEST_CANCEL: u16 = op(0x01, 0x001A);
const READ_REMOTE_FEATURES: u16 = op(0x01, 0x001B);
const READ_REMOTE_EXTENDED_FEATURES: u16 = op(0x01, 0x001C);
const READ_REMOTE_VERSION: u16 = op(0x01, 0x001D);
const READ_CLOCK_OFFSET: u16 = op(0x01, 0x001F);
const SETUP_SYNCHRONOUS_CONNECTION: u16 = op(0x01, 0x0028);
const IO_CAPABILITY_REQUEST_REPLY: u16 = op(0x01, 0x002B);
const USER_CONFIRMATION_REQUEST_REPLY: u16 = op(0x01, 0x002C);
const USER_CONFIRMATION_REQUEST_NEGATIVE_REPLY: u16 = op(0x01, 0x002D);
const USER_PASSKEY_REQUEST_REPLY: u16 = op(0x01, 0x002E);
const USER_PASSKEY_REQUEST_NEGATIVE_REPLY: u16 = op(0x01, 0x002F);
const IO_CAPABILITY_REQUEST_NEGATIVE_REPLY: u16 = op(0x01, 0x0034);

const SNIFF_MODE: u16 = op(0x02, 0x0003);
const EXIT_SNIFF_MODE: u16 = op(0x02, 0x0004);
const QOS_SETUP: u16 = op(0x02, 0x0007);
const ROLE_DISCOVERY: u16 = op(0x02, 0x0009);
const SWITCH_ROLE: u16 = op(0x02, 0x000B);
const READ_LINK_POLICY: u16 = op(0x02, 0x000C);
const WRITE_LINK_POLICY: u16 = op(0x02, 0x000D);
// Link Policy (§7.2).
const READ_DEFAULT_LINK_POLICY: u16 = op(0x02, 0x000E);
const WRITE_DEFAULT_LINK_POLICY: u16 = op(0x02, 0x000F);
// HciController & Baseband (§7.3).
const SET_EVENT_MASK: u16 = op(0x03, 0x0001);
const RESET: u16 = op(0x03, 0x0003);
const SET_EVENT_FILTER: u16 = op(0x03, 0x0005);
const READ_STORED_LINK_KEY: u16 = op(0x03, 0x000D);
const DELETE_STORED_LINK_KEY: u16 = op(0x03, 0x0012);
const WRITE_LOCAL_NAME: u16 = op(0x03, 0x0013);
const READ_LOCAL_NAME: u16 = op(0x03, 0x0014);
const READ_CONNECTION_ACCEPT_TIMEOUT: u16 = op(0x03, 0x0015);
const WRITE_CONNECTION_ACCEPT_TIMEOUT: u16 = op(0x03, 0x0016);
const READ_PAGE_TIMEOUT: u16 = op(0x03, 0x0017);
const WRITE_PAGE_TIMEOUT: u16 = op(0x03, 0x0018);
const READ_SCAN_ENABLE: u16 = op(0x03, 0x0019);
const WRITE_SCAN_ENABLE: u16 = op(0x03, 0x001A);
const READ_PAGE_SCAN_ACTIVITY: u16 = op(0x03, 0x001B);
const WRITE_PAGE_SCAN_ACTIVITY: u16 = op(0x03, 0x001C);
const READ_INQUIRY_SCAN_ACTIVITY: u16 = op(0x03, 0x001D);
const WRITE_INQUIRY_SCAN_ACTIVITY: u16 = op(0x03, 0x001E);
const READ_AUTHENTICATION_ENABLE: u16 = op(0x03, 0x001F);
const WRITE_AUTHENTICATION_ENABLE: u16 = op(0x03, 0x0020);
const READ_CLASS_OF_DEVICE: u16 = op(0x03, 0x0023);
const WRITE_CLASS_OF_DEVICE: u16 = op(0x03, 0x0024);
const READ_VOICE_SETTING: u16 = op(0x03, 0x0025);
const WRITE_VOICE_SETTING: u16 = op(0x03, 0x0026);
const READ_NUMBER_OF_SUPPORTED_IAC: u16 = op(0x03, 0x0038);
const READ_CURRENT_IAC_LAP: u16 = op(0x03, 0x0039);
const WRITE_CURRENT_IAC_LAP: u16 = op(0x03, 0x003A);
const READ_INQUIRY_SCAN_TYPE: u16 = op(0x03, 0x0042);
const WRITE_INQUIRY_SCAN_TYPE: u16 = op(0x03, 0x0043);
const READ_INQUIRY_MODE: u16 = op(0x03, 0x0044);
const WRITE_INQUIRY_MODE: u16 = op(0x03, 0x0045);
const READ_PAGE_SCAN_TYPE: u16 = op(0x03, 0x0046);
const WRITE_PAGE_SCAN_TYPE: u16 = op(0x03, 0x0047);
const READ_EXTENDED_INQUIRY_RESPONSE: u16 = op(0x03, 0x0051);
const WRITE_EXTENDED_INQUIRY_RESPONSE: u16 = op(0x03, 0x0052);
const READ_AUTOMATIC_FLUSH_TIMEOUT: u16 = op(0x03, 0x0027);
const WRITE_AUTOMATIC_FLUSH_TIMEOUT: u16 = op(0x03, 0x0028);
const READ_TRANSMIT_POWER_LEVEL: u16 = op(0x03, 0x002D);
const SET_CONTROLLER_TO_HOST_FLOW_CONTROL: u16 = op(0x03, 0x0031);
const HOST_BUFFER_SIZE: u16 = op(0x03, 0x0033);
const HOST_NUMBER_OF_COMPLETED_PACKETS: u16 = op(0x03, 0x0035);
const READ_LINK_SUPERVISION_TIMEOUT: u16 = op(0x03, 0x0036);
const WRITE_LINK_SUPERVISION_TIMEOUT: u16 = op(0x03, 0x0037);
const READ_SIMPLE_PAIRING_MODE: u16 = op(0x03, 0x0055);
const WRITE_SIMPLE_PAIRING_MODE: u16 = op(0x03, 0x0056);
const READ_INQUIRY_RESPONSE_TX_POWER: u16 = op(0x03, 0x0058);
const READ_LE_HOST_SUPPORT: u16 = op(0x03, 0x006C);
const WRITE_LE_HOST_SUPPORT: u16 = op(0x03, 0x006D);
// Informational (§7.4).
const READ_LOCAL_VERSION: u16 = op(0x04, 0x0001);
const READ_LOCAL_COMMANDS: u16 = op(0x04, 0x0002);
const READ_LOCAL_FEATURES: u16 = op(0x04, 0x0003);
const READ_LOCAL_EXTENDED_FEATURES: u16 = op(0x04, 0x0004);
const READ_BUFFER_SIZE: u16 = op(0x04, 0x0005);
const READ_BD_ADDR: u16 = op(0x04, 0x0009);
// Status Parameters (§7.5).
const READ_LINK_QUALITY: u16 = op(0x05, 0x0003);
const READ_RSSI: u16 = op(0x05, 0x0005);
const READ_ENCRYPTION_KEY_SIZE: u16 = op(0x05, 0x0008);
// LE HciController (§7.8).
const LE_SET_EVENT_MASK: u16 = op(0x08, 0x0001);
const LE_READ_BUFFER_SIZE: u16 = op(0x08, 0x0002);
const LE_READ_LOCAL_FEATURES: u16 = op(0x08, 0x0003);
const LE_SET_RANDOM_ADDRESS: u16 = op(0x08, 0x0005);
const LE_SET_ADVERTISING_PARAMETERS: u16 = op(0x08, 0x0006);
const LE_READ_ADVERTISING_TX_POWER: u16 = op(0x08, 0x0007);
const LE_SET_ADVERTISING_DATA: u16 = op(0x08, 0x0008);
const LE_SET_SCAN_RESPONSE_DATA: u16 = op(0x08, 0x0009);
const LE_SET_ADVERTISING_ENABLE: u16 = op(0x08, 0x000A);
const LE_SET_SCAN_PARAMETERS: u16 = op(0x08, 0x000B);
const LE_SET_SCAN_ENABLE: u16 = op(0x08, 0x000C);
const LE_READ_ACCEPT_LIST_SIZE: u16 = op(0x08, 0x000F);
const LE_CLEAR_ACCEPT_LIST: u16 = op(0x08, 0x0010);
const LE_CREATE_CONNECTION: u16 = op(0x08, 0x000D);
const LE_CREATE_CONNECTION_CANCEL: u16 = op(0x08, 0x000E);
const LE_ADD_TO_ACCEPT_LIST: u16 = op(0x08, 0x0011);
const LE_REMOVE_FROM_ACCEPT_LIST: u16 = op(0x08, 0x0012);
const LE_CONNECTION_UPDATE: u16 = op(0x08, 0x0013);
const LE_SET_HOST_CHANNEL_CLASSIFICATION: u16 = op(0x08, 0x0014);
const LE_READ_CHANNEL_MAP: u16 = op(0x08, 0x0015);
const LE_READ_REMOTE_FEATURES: u16 = op(0x08, 0x0016);
const LE_ENCRYPT: u16 = op(0x08, 0x0017);
const LE_RAND: u16 = op(0x08, 0x0018);
const LE_ENABLE_ENCRYPTION: u16 = op(0x08, 0x0019);
const LE_READ_SUPPORTED_STATES: u16 = op(0x08, 0x001C);

/// Every command the controller answers, with its place in the Supported Commands bitmap
/// (§6.27: octet, then bit). Read Local Supported Commands is not in the bitmap: every
/// controller has it.
const COMMANDS: &[(u16, u8, u8)] = &[
    (INQUIRY, 0, 0),
    (INQUIRY_CANCEL, 0, 1),
    (CREATE_CONNECTION, 0, 4),
    (DISCONNECT, 0, 5),
    (CREATE_CONNECTION_CANCEL, 0, 7),
    (LINK_KEY_REQUEST_REPLY, 1, 2),
    (LINK_KEY_REQUEST_NEGATIVE_REPLY, 1, 3),
    (CHANGE_CONNECTION_PACKET_TYPE, 1, 6),
    (AUTHENTICATION_REQUESTED, 1, 7),
    (SET_CONNECTION_ENCRYPTION, 2, 0),
    (REMOTE_NAME_REQUEST, 2, 3),
    (REMOTE_NAME_REQUEST_CANCEL, 2, 4),
    (READ_REMOTE_FEATURES, 2, 5),
    (READ_REMOTE_EXTENDED_FEATURES, 2, 6),
    (READ_REMOTE_VERSION, 2, 7),
    (READ_CLOCK_OFFSET, 3, 0),
    (SNIFF_MODE, 4, 2),
    (EXIT_SNIFF_MODE, 4, 3),
    (QOS_SETUP, 4, 6),
    (ROLE_DISCOVERY, 4, 7),
    (SWITCH_ROLE, 5, 0),
    (READ_LINK_POLICY, 5, 1),
    (WRITE_LINK_POLICY, 5, 2),
    (READ_DEFAULT_LINK_POLICY, 5, 3),
    (WRITE_DEFAULT_LINK_POLICY, 5, 4),
    (SET_EVENT_MASK, 5, 6),
    (RESET, 5, 7),
    (SET_EVENT_FILTER, 6, 0),
    (READ_STORED_LINK_KEY, 6, 5),
    (DELETE_STORED_LINK_KEY, 6, 7),
    (WRITE_LOCAL_NAME, 7, 0),
    (READ_LOCAL_NAME, 7, 1),
    (READ_CONNECTION_ACCEPT_TIMEOUT, 7, 2),
    (WRITE_CONNECTION_ACCEPT_TIMEOUT, 7, 3),
    (READ_PAGE_TIMEOUT, 7, 4),
    (WRITE_PAGE_TIMEOUT, 7, 5),
    (READ_SCAN_ENABLE, 7, 6),
    (WRITE_SCAN_ENABLE, 7, 7),
    (READ_PAGE_SCAN_ACTIVITY, 8, 0),
    (WRITE_PAGE_SCAN_ACTIVITY, 8, 1),
    (READ_INQUIRY_SCAN_ACTIVITY, 8, 2),
    (WRITE_INQUIRY_SCAN_ACTIVITY, 8, 3),
    (READ_AUTHENTICATION_ENABLE, 8, 4),
    (WRITE_AUTHENTICATION_ENABLE, 8, 5),
    (READ_CLASS_OF_DEVICE, 9, 0),
    (WRITE_CLASS_OF_DEVICE, 9, 1),
    (READ_VOICE_SETTING, 9, 2),
    (WRITE_VOICE_SETTING, 9, 3),
    (READ_AUTOMATIC_FLUSH_TIMEOUT, 9, 4),
    (WRITE_AUTOMATIC_FLUSH_TIMEOUT, 9, 5),
    (READ_TRANSMIT_POWER_LEVEL, 10, 2),
    (SET_CONTROLLER_TO_HOST_FLOW_CONTROL, 10, 5),
    (HOST_BUFFER_SIZE, 10, 6),
    (HOST_NUMBER_OF_COMPLETED_PACKETS, 10, 7),
    (READ_LINK_SUPERVISION_TIMEOUT, 11, 0),
    (WRITE_LINK_SUPERVISION_TIMEOUT, 11, 1),
    (READ_NUMBER_OF_SUPPORTED_IAC, 11, 2),
    (READ_CURRENT_IAC_LAP, 11, 3),
    (WRITE_CURRENT_IAC_LAP, 11, 4),
    (READ_INQUIRY_SCAN_TYPE, 12, 4),
    (WRITE_INQUIRY_SCAN_TYPE, 12, 5),
    (READ_INQUIRY_MODE, 12, 6),
    (WRITE_INQUIRY_MODE, 12, 7),
    (READ_PAGE_SCAN_TYPE, 13, 0),
    (WRITE_PAGE_SCAN_TYPE, 13, 1),
    (READ_LOCAL_VERSION, 14, 3),
    (READ_LOCAL_FEATURES, 14, 5),
    (READ_LOCAL_EXTENDED_FEATURES, 14, 6),
    (READ_BUFFER_SIZE, 14, 7),
    (READ_BD_ADDR, 15, 1),
    (READ_LINK_QUALITY, 15, 4),
    (READ_RSSI, 15, 5),
    (READ_EXTENDED_INQUIRY_RESPONSE, 17, 0),
    (WRITE_EXTENDED_INQUIRY_RESPONSE, 17, 1),
    (READ_SIMPLE_PAIRING_MODE, 17, 5),
    (WRITE_SIMPLE_PAIRING_MODE, 17, 6),
    (SETUP_SYNCHRONOUS_CONNECTION, 16, 3),
    (READ_INQUIRY_RESPONSE_TX_POWER, 18, 0),
    (IO_CAPABILITY_REQUEST_REPLY, 18, 7),
    (USER_CONFIRMATION_REQUEST_REPLY, 19, 0),
    (USER_CONFIRMATION_REQUEST_NEGATIVE_REPLY, 19, 1),
    (USER_PASSKEY_REQUEST_REPLY, 19, 2),
    (USER_PASSKEY_REQUEST_NEGATIVE_REPLY, 19, 3),
    (IO_CAPABILITY_REQUEST_NEGATIVE_REPLY, 20, 3),
    (READ_ENCRYPTION_KEY_SIZE, 20, 4),
    (READ_LE_HOST_SUPPORT, 24, 5),
    (WRITE_LE_HOST_SUPPORT, 24, 6),
    (LE_SET_EVENT_MASK, 25, 0),
    (LE_READ_BUFFER_SIZE, 25, 1),
    (LE_READ_LOCAL_FEATURES, 25, 2),
    (LE_SET_RANDOM_ADDRESS, 25, 4),
    (LE_SET_ADVERTISING_PARAMETERS, 25, 5),
    (LE_READ_ADVERTISING_TX_POWER, 25, 6),
    (LE_SET_ADVERTISING_DATA, 25, 7),
    (LE_SET_SCAN_RESPONSE_DATA, 26, 0),
    (LE_SET_ADVERTISING_ENABLE, 26, 1),
    (LE_SET_SCAN_PARAMETERS, 26, 2),
    (LE_SET_SCAN_ENABLE, 26, 3),
    (LE_CREATE_CONNECTION, 26, 4),
    (LE_CREATE_CONNECTION_CANCEL, 26, 5),
    (LE_READ_ACCEPT_LIST_SIZE, 26, 6),
    (LE_CLEAR_ACCEPT_LIST, 26, 7),
    (LE_ADD_TO_ACCEPT_LIST, 27, 0),
    (LE_REMOVE_FROM_ACCEPT_LIST, 27, 1),
    (LE_CONNECTION_UPDATE, 27, 2),
    (LE_SET_HOST_CHANNEL_CLASSIFICATION, 27, 3),
    (LE_READ_CHANNEL_MAP, 27, 4),
    (LE_READ_REMOTE_FEATURES, 27, 5),
    (LE_ENCRYPT, 27, 6),
    (LE_RAND, 27, 7),
    (LE_ENABLE_ENCRYPTION, 28, 0),
    (LE_READ_SUPPORTED_STATES, 28, 3),
];

/// LMP features, page 0 (Vol 2 Part C §3.3), bit by bit: encryption (bit 2), role switch
/// (bit 5), sniff mode (bit 7), SCO links with HV2 and HV3 packets (bits 11 to 13), CVSD
/// (bit 16), eSCO links (bit 31), LE Supported (Controller) (bit 38), Extended Inquiry Response
/// (bit 48), LE and BR/EDR at once (bit 49), Secure Simple Pairing (bit 51) and Extended
/// features (bit 63, so a host reads page 1). The voice features let a host set up a call's
/// audio. Windows 11 unloads its driver from an adapter without role switch or sniff mode ("A
/// required feature (LMP) is not supported"), and leaves LE off without bit 49. It needs no
/// other bit that is not here. The rest, such as multi-slot packets, describe a radio link
/// there is none of.
const FEATURES: [u8; 8] = [0xA4, 0x38, 0x01, 0x80, 0x40, 0x00, 0x0B, 0x80];
/// The last extended features page: page 1, the host's features.
const MAX_FEATURES_PAGE: u8 = 1;
/// LE features (Vol 6 Part B §4.6): LE Encryption (bit 0), which pairing needs. The
/// peripherals have it too.
const LE_FEATURES: [u8; 8] = [0x01, 0, 0, 0, 0, 0, 0, 0];
/// The LE states the controller can be in at once (§7.8.27), as 4.2 controllers commonly report
/// them: every combination of the 4.1 states.
const LE_STATES: [u8; 8] = [0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x03, 0x00, 0x00];
/// Largest ACL data packet the controller takes from the host, and how many it buffers; the
/// same for SCO data: the common values for USB controllers.
const ACL_MTU: u16 = 1021;
const ACL_PACKETS: u16 = 8;
const SCO_MTU: u8 = 64;
const SCO_PACKETS: u16 = 8;
/// LE ACL buffers of their own (§7.8.2), each the longest LE data PDU payload.
const LE_ACL_MTU: u16 = 251;
const LE_ACL_PACKETS: u8 = 8;
/// Every LE data channel, 0 to 36 (§7.8.19).
const ALL_LE_CHANNELS: [u8; 5] = [0xFF, 0xFF, 0xFF, 0xFF, 0x1F];
/// Entries the LE Filter Accept List holds (§7.8.14).
const ACCEPT_LIST_SIZE: usize = 8;
/// The IAC LAPs the controller can listen for at once: the general and the limited one, as
/// a host needs both for limited discoverable mode.
const SUPPORTED_IAC: u8 = 2;
/// The General Inquiry Access Code's LAP (Assigned Numbers §2.2), little-endian.
const GIAC: [u8; 3] = [0x33, 0x8B, 0x9E];
/// An inquiry's length is in units of 1.28 s (§7.1.1).
const INQUIRY_UNIT_US: u64 = 1_280_000;
/// The default Event_Mask (§7.3.1).
const DEFAULT_EVENT_MASK: u64 = 0x0000_1FFF_FFFF_FFFF;
/// Unknown opcodes kept for `get`, past which no more are noted.
const MAX_UNKNOWN: usize = 32;
/// The local name's field is 248 octets, NUL-padded (§7.3.11).
const NAME_LEN: usize = 248;
/// The extended inquiry response's field is 240 octets (§7.3.56).
const EIR_LEN: usize = 240;

/// How the controller answers one command.
enum Reply {
    /// A Command Complete event with these return parameters, the status first.
    Complete(Vec<u8>),
    /// A Command Status event: the command started, and events of its own follow.
    Status(u8),
    /// No event: Host Number Of Completed Packets has none unless it is wrong (§7.3.40).
    Nothing,
}

/// What a host can set, and what `Reset` puts back.
#[derive(Debug, Clone)]
struct Settings {
    event_mask: u64,
    name: Vec<u8>,
    class: [u8; 3],
    /// Inquiry scan (bit 0) and page scan (bit 1), as Write Scan Enable sets them.
    scan_enable: u8,
    page_scan_activity: [u8; 4],
    inquiry_scan_activity: [u8; 4],
    page_scan_type: u8,
    inquiry_scan_type: u8,
    inquiry_mode: u8,
    page_timeout: u16,
    accept_timeout: u16,
    authentication: u8,
    voice: u16,
    link_policy: u16,
    iac: Vec<[u8; 3]>,
    eir: (u8, Vec<u8>),
    simple_pairing: bool,
    le_host: bool,
    /// Whether ACL data for the host waits for room in the host's buffers, and how many
    /// packets those hold (§7.3.38, §7.3.39).
    host_flow_control: bool,
    host_acl_packets: u16,
    le_event_mask: u64,
    /// The LE data channels the host has not ruled out, a bit for each of the 37.
    le_channels: [u8; 5],
    random_address: Option<[u8; 6]>,
    advertising_parameters: Vec<u8>,
    advertising: bool,
    scanning: bool,
    /// Whether a scan asks for scan responses (LE Set Scan Parameters' type 1).
    active_scan: bool,
    /// Whether a scan reports only devices on the filter accept list (filter policy 1).
    accept_list_only: bool,
    /// Whether a scan reports each device once (LE Set Scan Enable's Filter_Duplicates).
    filter_duplicates: bool,
    accept_list: Vec<(u8, [u8; 6])>,
    /// When the running inquiry ends, in the caller's microseconds.
    inquiry_until: Option<u64>,
    /// When it started, and the inquiry access code it asks for.
    inquiry_started: u64,
    inquiry_lap: [u8; 3],
    /// The connection LE Create Connection is waiting to make.
    connecting: Option<Connecting>,
}

/// What LE Create Connection asked for (§7.8.12).
#[derive(Debug, Clone)]
struct Connecting {
    /// Connect to whichever device on the filter accept list advertises first, not `peer`.
    accept_list: bool,
    /// The address type and address.
    peer: (u8, [u8; 6]),
    parameters: Parameters,
    /// The address type the controller connects with: 0 public, 1 random (2 and 3, a
    /// resolvable private address, fall back to them: there is no resolving list).
    own_type: u8,
}

/// A connection's interval (1.25 ms units), peripheral latency and supervision timeout (10 ms
/// units), as the LE Connection Complete and Update Complete events carry them.
#[derive(Debug, Clone, Copy)]
struct Parameters {
    interval: u16,
    latency: u16,
    timeout: u16,
}

impl Parameters {
    /// From a minimum and maximum interval, a latency and a timeout, as LE Create Connection
    /// and LE Connection Update give them; `None` if out of range (§7.8.12). The connection
    /// takes the minimum interval.
    fn parse(p: &[u8]) -> Option<Self> {
        let at = |i: usize| u16::from_le_bytes([p[i], p[i + 1]]);
        let (min, max, latency, timeout) = (at(0), at(2), at(4), at(6));
        let ok = (0x0006..=0x0C80).contains(&min)
            && min <= max
            && max <= 0x0C80
            && latency <= 0x01F3
            && (0x000A..=0x0C80).contains(&timeout);
        ok.then_some(Parameters {
            interval: min,
            latency,
            timeout,
        })
    }

    fn bytes(self) -> Vec<u8> {
        [self.interval, self.latency, self.timeout]
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect()
    }
}

/// A connection to a peripheral, with the L2CAP frame its ACL data is building up.
#[derive(Debug)]
struct Link {
    handle: u16,
    /// The peripheral's id.
    peer: String,
    parameters: Parameters,
    /// ATT_MTU on this connection.
    mtu: u16,
    rx: Vec<u8>,
    /// The two addresses, as SMP takes them.
    addresses: Addresses,
    /// The key the link is encrypted with.
    encryption: Option<Key>,
    /// The peripheral's keys for the host, sent once the host has had the event that says the
    /// link is encrypted (Vol 3 Part H §3.6.1: keys go only over an encrypted link).
    keys_due: Vec<Vec<u8>>,
}

impl Settings {
    /// As a controller starts, and as `Reset` leaves it (§7.3.2): every parameter at its
    /// default, nothing running.
    fn new(name: &str) -> Self {
        let mut padded = name.as_bytes().to_vec();
        padded.truncate(NAME_LEN);
        Settings {
            event_mask: DEFAULT_EVENT_MASK,
            name: padded,
            class: [0; 3],
            scan_enable: 0,
            // Defaults of §7.3.19 and §7.3.21: an interval of 0x0800 slots, a window of 0x0012.
            page_scan_activity: [0x00, 0x08, 0x12, 0x00],
            inquiry_scan_activity: [0x00, 0x10, 0x12, 0x00],
            page_scan_type: 0,
            inquiry_scan_type: 0,
            inquiry_mode: 0,
            page_timeout: 0x2000,
            accept_timeout: 0x1F40,
            authentication: 0,
            voice: 0x0060,
            link_policy: 0,
            iac: vec![GIAC],
            eir: (0, vec![0; EIR_LEN]),
            simple_pairing: false,
            le_host: false,
            host_flow_control: false,
            host_acl_packets: 0,
            le_event_mask: 0x1F,
            le_channels: ALL_LE_CHANNELS,
            random_address: None,
            advertising_parameters: Vec::new(),
            advertising: false,
            scanning: false,
            active_scan: false,
            accept_list_only: false,
            filter_duplicates: false,
            accept_list: Vec::new(),
            inquiry_until: None,
            inquiry_started: 0,
            inquiry_lap: GIAC,
            connecting: None,
        }
    }
}

/// The adapter's controller. [`HciController::command`] takes each HCI command the host sends,
/// and [`HciController::take_event`] gives the events it answers with, in order.
#[derive(Debug)]
pub struct HciController {
    address: [u8; 6],
    default_name: String,
    settings: Settings,
    events: VecDeque<Vec<u8>>,
    /// xorshift64 state for LE Rand: seeded from the address, so a run can be repeated.
    rng: u64,
    resets: u32,
    commands: u64,
    unknown: Vec<u16>,
    /// The peripherals in range. A reset leaves them: they are not the controller's.
    air: Vec<InRange>,
    links: Vec<Link>,
    next_handle: u16,
    /// ACL data packets for the host, in order.
    acl_out: VecDeque<Vec<u8>>,
    /// ACL packets in the host's buffers, by connection handle, under host flow control.
    host_holds: Vec<(u16, u16)>,
    /// The Classic peripherals in range, and the BR/EDR connections to them.
    classic_air: Vec<ClassicInRange>,
    classic_links: Vec<ClassicLink>,
    /// A page to an address nobody answers, and when it times out.
    paging: Option<([u8; 6], u64)>,
}

/// A peripheral in range, and what the host's scans have had of it.
#[derive(Debug)]
struct InRange {
    id: String,
    peripheral: Peripheral,
    /// When it next advertises, in the caller's microseconds.
    due: u64,
    /// Whether this scan has reported its advertising, and its scan response, already: a
    /// scan that filters duplicates reports each once (§7.8.11).
    reported: bool,
    responded: bool,
    /// Advertising reports the host has had of it since it was plugged.
    delivered: u64,
    /// Whether it advertises when not connected (`ble advertise`).
    advertise: bool,
    /// Whether it is in range at all (`ble range`).
    in_range: bool,
}

impl HciController {
    /// A controller named `name`, whose public address comes from the device's `serial`.
    pub fn new(name: &str, serial: &str) -> Self {
        let address = bluetooth_address(serial);
        let seed = address.iter().fold(0x9E37_79B9_7F4A_7C15u64, |h, b| {
            (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3)
        });
        HciController {
            address,
            default_name: name.to_string(),
            settings: Settings::new(name),
            events: VecDeque::new(),
            rng: seed | 1,
            resets: 0,
            commands: 0,
            unknown: Vec::new(),
            air: Vec::new(),
            links: Vec::new(),
            next_handle: 1,
            acl_out: VecDeque::new(),
            host_holds: Vec::new(),
            classic_air: Vec::new(),
            classic_links: Vec::new(),
            paging: None,
        }
    }

    /// The public device address (BD_ADDR), most significant octet first.
    pub fn address(&self) -> [u8; 6] {
        self.address
    }

    /// One HCI command packet (§5.4.1): its opcode, parameter length and parameters, without
    /// a packet indicator. `now` is the caller's clock in microseconds.
    pub fn command(&mut self, packet: &[u8], now: u64) {
        let Some((&[lo, hi, len], params)) = packet.split_first_chunk::<3>() else {
            return;
        };
        let opcode = u16::from_le_bytes([lo, hi]);
        self.commands += 1;
        // Events a command causes come after its own Command Complete or Status.
        let before = self.events.len();
        let reply = if params.len() != len as usize {
            Reply::Complete(vec![INVALID_PARAMETERS])
        } else {
            self.answer(opcode, params, now)
        };
        let e = match reply {
            Reply::Complete(params) => {
                let mut e = vec![EV_COMMAND_COMPLETE, (3 + params.len()) as u8, 1];
                e.extend_from_slice(&opcode.to_le_bytes());
                e.extend_from_slice(&params);
                e
            }
            Reply::Status(status) => {
                let mut e = vec![EV_COMMAND_STATUS, 4, status, 1];
                e.extend_from_slice(&opcode.to_le_bytes());
                e
            }
            Reply::Nothing => return,
        };
        self.events.insert(before, e);
    }

    /// Let time pass to `now`: an inquiry that has run its length ends, and each peripheral due
    /// to advertise does. A connection waiting for it is made, or a scan reports it.
    pub fn tick(&mut self, now: u64) {
        // Keys wait until every event before them is taken, the Encryption Change among them.
        if self.events.is_empty() {
            let due: Vec<(u16, Vec<Vec<u8>>)> = self
                .links
                .iter_mut()
                .filter(|l| !l.keys_due.is_empty())
                .map(|l| (l.handle, std::mem::take(&mut l.keys_due)))
                .collect();
            for (handle, pdus) in due {
                for pdu in pdus {
                    self.send_acl(handle, &l2cap::frame(l2cap::SMP, &pdu));
                }
            }
        }
        // A device answers an inquiry before it ends.
        self.bredr_tick(now);
        if self.settings.inquiry_until.is_some_and(|end| now >= end) {
            self.settings.inquiry_until = None;
            self.event(EV_INQUIRY_COMPLETE, &[SUCCESS]);
        }
        let s = &self.settings;
        let links = &self.links;
        let mut reports = Vec::new();
        let mut connect = None;
        // A connected peripheral does not advertise.
        for p in self.air.iter_mut().filter(|p| {
            p.due <= now && p.advertise && p.in_range && !links.iter().any(|l| l.peer == p.id)
        }) {
            // From now, not from when it was due: a late tick does not make up the reports
            // it missed in a burst.
            p.due = now + ADVERTISING_INTERVAL_US;
            let address = p.peripheral.address();
            // The initiator answers the first advertising it is waiting for with a connection
            // request (Vol 6 Part B §4.4.4).
            if let Some(c) = &s.connecting {
                let wanted = if c.accept_list {
                    s.accept_list.contains(&(RANDOM_ADDRESS, address))
                } else {
                    c.peer.0 & 1 == RANDOM_ADDRESS && c.peer.1 == address
                };
                if wanted && connect.is_none() {
                    connect = Some(p.id.clone());
                    continue;
                }
            }
            if !s.scanning
                || (s.accept_list_only && !s.accept_list.contains(&(RANDOM_ADDRESS, address)))
            {
                continue;
            }
            if !(s.filter_duplicates && p.reported) {
                reports.push(report(
                    ADV_IND,
                    &p.peripheral,
                    p.peripheral.advertising_data(),
                ));
                p.reported = true;
                p.delivered += 1;
            }
            if s.active_scan && !(s.filter_duplicates && p.responded) {
                reports.push(report(
                    SCAN_RSP,
                    &p.peripheral,
                    p.peripheral.scan_response(),
                ));
                p.responded = true;
            }
        }
        for r in reports {
            self.le_event(LE_ADVERTISING_REPORT, &r);
        }
        if let Some(id) = connect {
            self.connect(&id);
        }
    }

    /// Make the connection LE Create Connection waits for, to peripheral `id`.
    fn connect(&mut self, id: &str) {
        let Some(c) = self.settings.connecting.take() else {
            return;
        };
        let Some(p) = self.air.iter().find(|p| p.id == id) else {
            return;
        };
        let address = p.peripheral.address();
        let own = if c.own_type & 1 == 0 {
            (self.address, 0)
        } else {
            (self.settings.random_address.unwrap_or(self.address), 1)
        };
        let smp_address = |(a, kind): ([u8; 6], u8)| {
            let mut out = [kind; 7];
            out[..6].copy_from_slice(&reversed(a));
            out
        };
        let addresses = Addresses {
            initiator: smp_address(own),
            responder: smp_address((address, RANDOM_ADDRESS)),
        };
        let handle = self.new_handle();
        self.links.push(Link {
            handle,
            peer: id.to_string(),
            parameters: c.parameters,
            mtu: att::DEFAULT_MTU,
            rx: Vec::new(),
            addresses,
            encryption: None,
            keys_due: Vec::new(),
        });
        let mut e = vec![SUCCESS];
        e.extend_from_slice(&handle.to_le_bytes());
        e.extend_from_slice(&[CENTRAL, RANDOM_ADDRESS]);
        e.extend_from_slice(&reversed(address));
        e.extend(c.parameters.bytes());
        // Central clock accuracy: for a peripheral to know; the controller is the central.
        e.push(0);
        self.le_event(LE_CONNECTION_COMPLETE, &e);
    }

    /// A connection ended: its data not yet sent goes with it, and the host's buffers that held
    /// its data are free (Vol 4 Part E §7.7.5). Sent later, it would count against buffers that
    /// the host never says are free again.
    fn flush(&mut self, handle: u16) {
        self.host_holds.retain(|(h, _)| *h != handle);
        self.acl_out
            .retain(|p| u16::from_le_bytes([p[0], p[1]]) & 0x0FFF != handle);
    }

    /// End connection `index`, for `reason`: a pairing under way is abandoned, the peripheral
    /// forgets the subscriptions of a host it has no bond with, and it advertises again at
    /// once.
    fn disconnect(&mut self, index: usize, reason: u8) {
        let link = self.links.remove(index);
        self.flush(link.handle);
        if let Some(p) = self.air.iter_mut().find(|p| p.id == link.peer) {
            let (gatt, smp) = p.peripheral.servers();
            smp.disconnected();
            gatt.disconnected(smp.bonded());
            p.due = 0;
        }
        let mut e = vec![SUCCESS];
        e.extend_from_slice(&link.handle.to_le_bytes());
        e.push(reason);
        self.event(EV_DISCONNECTION_COMPLETE, &e);
    }

    /// One HCI ACL data packet from the host (§5.4.2): a connection handle and flags, the data
    /// length, then the data. The fragments of an L2CAP frame are joined, and a whole frame
    /// goes to the peripheral, whose answer comes back from [`HciController::take_acl`].
    pub fn acl(&mut self, packet: &[u8]) {
        let Some((&[a, b, c, d], data)) = packet.split_first_chunk::<4>() else {
            return;
        };
        let head = u16::from_le_bytes([a, b]);
        let handle = head & 0x0FFF;
        if data.len() != u16::from_le_bytes([c, d]) as usize {
            return;
        }
        // Data for a handle that is gone is dropped, as a controller drops it.
        let le = self.links.iter().position(|l| l.handle == handle);
        let classic = self.classic_links.iter().position(|l| l.handle == handle);
        if le.is_none() && classic.is_none() {
            return;
        }
        // On the air at once, so its buffer is free again (§7.7.19).
        let [lo, hi] = handle.to_le_bytes();
        self.push_event(EV_COMPLETED_PACKETS, &[1, lo, hi, 1, 0]);
        let Some(i) = le else {
            self.classic_acl(classic.expect("a BR/EDR link"), head, data);
            return;
        };
        let link = &mut self.links[i];
        if head >> 12 & 0b11 == PB_CONTINUING {
            link.rx.extend_from_slice(data);
        } else {
            link.rx = data.to_vec();
        }
        let Some(&[l0, l1, c0, c1]) = link.rx.first_chunk::<4>() else {
            return;
        };
        let length = u16::from_le_bytes([l0, l1]) as usize;
        if link.rx.len() < 4 + length {
            return;
        }
        let frame = std::mem::take(&mut link.rx);
        let Some(p) = self.air.iter_mut().find(|p| p.id == link.peer) else {
            return;
        };
        let (gatt, smp) = p.peripheral.servers();
        let answers = l2cap::receive(
            u16::from_le_bytes([c0, c1]),
            &frame[4..4 + length],
            gatt,
            smp,
            &mut link.mtu,
            link.addresses,
        );
        for (cid, payload) in answers {
            self.send_acl(handle, &l2cap::frame(cid, &payload));
        }
    }

    /// LE Enable Encryption on connection `index`, with the key the host holds for the
    /// peripheral (Vol 6 Part B §5.1.3): the peripheral looks the key up by its EDIV and Rand.
    /// It has none, and the link stays as it was; it has another, and the first packet each
    /// way fails its MIC check, which ends the connection.
    fn encrypt(&mut self, index: usize, ediv: u16, rand: [u8; 8], ltk: [u8; 16]) {
        let link = &mut self.links[index];
        let [lo, hi] = link.handle.to_le_bytes();
        let Some(p) = self.air.iter_mut().find(|p| p.id == link.peer) else {
            return;
        };
        let (gatt, smp) = p.peripheral.servers();
        let Some(key) = smp.key_for(ediv, rand) else {
            self.event(EV_ENCRYPTION_CHANGE, &[PIN_OR_KEY_MISSING, lo, hi, 0]);
            return;
        };
        if key.ltk != ltk {
            self.disconnect(index, MIC_FAILURE);
            return;
        }
        let refresh = link.encryption.replace(key).is_some();
        link.keys_due = smp.encrypted(&key);
        gatt.set_link(LinkSecurity {
            encrypted: true,
            authenticated: key.authenticated,
            bonded: smp.bonded(),
        });
        if refresh {
            self.event(EV_KEY_REFRESH_COMPLETE, &[SUCCESS, lo, hi]);
        } else {
            self.event(EV_ENCRYPTION_CHANGE, &[SUCCESS, lo, hi, 1]);
        }
    }

    /// SMP PDUs from the peripheral, to the host on connection `index`.
    fn send_smp(&mut self, index: Option<usize>, pdus: Vec<Vec<u8>>) {
        let Some(handle) = index.map(|i| self.links[i].handle) else {
            return;
        };
        for pdu in pdus {
            self.send_acl(handle, &l2cap::frame(l2cap::SMP, &pdu));
        }
    }

    /// An L2CAP frame for the host, in ACL packets of at most the LE buffer size.
    fn send_acl(&mut self, handle: u16, frame: &[u8]) {
        for (n, chunk) in frame.chunks(LE_ACL_MTU as usize).enumerate() {
            let pb = if n == 0 { PB_FIRST } else { PB_CONTINUING };
            let mut packet = (handle | pb << 12).to_le_bytes().to_vec();
            packet.extend_from_slice(&(chunk.len() as u16).to_le_bytes());
            packet.extend_from_slice(chunk);
            self.acl_out.push_back(packet);
        }
    }

    /// The next ACL data packet for the host (§5.4.2), with its header.
    pub fn take_acl(&mut self) -> Option<Vec<u8>> {
        let s = &self.settings;
        if !s.host_flow_control || s.host_acl_packets == 0 {
            return self.acl_out.pop_front();
        }
        // The host's buffers are full: the data waits until it says it has processed some.
        if self
            .host_holds
            .iter()
            .map(|&(_, n)| u32::from(n))
            .sum::<u32>()
            >= u32::from(s.host_acl_packets)
        {
            return None;
        }
        let packet = self.acl_out.pop_front()?;
        let handle = u16::from_le_bytes([packet[0], packet[1]]) & 0x0FFF;
        match self.host_holds.iter_mut().find(|(h, _)| *h == handle) {
            Some((_, n)) => *n += 1,
            None => self.host_holds.push((handle, 1)),
        }
        Some(packet)
    }

    /// What `ble <id> <words>` asks of a peripheral. Returns what came of it.
    pub fn peripheral_command(&mut self, id: &str, command: &BleCommand) -> Result<Value> {
        if let Some(result) = self.classic_command(id, command) {
            return result;
        }
        let link = self.links.iter().position(|l| l.peer == id);
        let Some(p) = self.air.iter_mut().find(|p| p.id == id) else {
            return Err(Error::internal(format!("{id} is not on the air")));
        };
        Ok(match command {
            BleCommand::Set {
                characteristic,
                value,
            } => {
                p.peripheral.gatt().set(*characteristic, value)?;
                json!({ "set": characteristic.to_string() })
            }
            BleCommand::Notify {
                characteristic,
                value,
            } => {
                let mtu = link.map(|i| self.links[i].mtu);
                match p
                    .peripheral
                    .gatt()
                    .notification(*characteristic, value.as_deref(), mtu)?
                {
                    Ok((kind, pdu)) => {
                        let handle = self.links[link.expect("a host to send to")].handle;
                        self.send_acl(handle, &l2cap::frame(l2cap::ATT, &pdu));
                        json!({ "sent": kind })
                    }
                    Err(why) => json!({ "sent": null, "why": why }),
                }
            }
            BleCommand::Fail {
                characteristic,
                error,
            } => {
                p.peripheral.gatt().fail(*characteristic, *error)?;
                json!({ "failing": error.map(super::att_error_name) })
            }
            BleCommand::Advertise(on) => {
                p.advertise = *on;
                p.due = 0;
                json!({ "advertise": on })
            }
            BleCommand::Rssi(dbm) => {
                p.peripheral.set_rssi(*dbm);
                json!({ "rssi": dbm })
            }
            BleCommand::Range(in_range) => {
                p.in_range = *in_range;
                p.due = 0;
                // Out of range, the host stops hearing it, and the connection times out.
                if let (false, Some(i)) = (*in_range, link) {
                    self.disconnect(i, CONNECTION_TIMEOUT);
                }
                json!({ "in_range": in_range })
            }
            BleCommand::Disconnect => {
                let Some(i) = link else {
                    return Err(Error::invalid(format!("{id} is not connected")));
                };
                self.disconnect(i, REMOTE_USER_TERMINATED);
                json!({ "disconnected": true })
            }
            BleCommand::Pair => {
                if link.is_none() {
                    return Err(Error::invalid(format!(
                        "{id} is not connected: a host pairs over a connection"
                    )));
                }
                let pdu = p.peripheral.smp().security_request();
                self.send_smp(link, vec![pdu]);
                json!({ "requested": true })
            }
            BleCommand::Passkey(passkey) => {
                let pdus = p.peripheral.smp().passkey(*passkey)?;
                self.send_smp(link, pdus);
                json!({ "passkey": format!("{passkey:06}") })
            }
            BleCommand::Confirm(yes) => {
                let pdus = p.peripheral.smp().confirm_number(*yes)?;
                self.send_smp(link, pdus);
                json!({ "confirmed": yes })
            }
            BleCommand::Forget => {
                let bonded = p.peripheral.smp().bonded();
                p.peripheral.smp().forget();
                json!({ "forgot": bonded })
            }
        })
    }

    /// A HID peripheral's input report, for the connected host. Returns what came of it, as
    /// `ble <id> notify` does.
    pub fn peripheral_input(&mut self, id: &str, report: &[u8]) -> Result<Value> {
        let link = self.links.iter().position(|l| l.peer == id);
        let Some(p) = self.air.iter_mut().find(|p| p.id == id) else {
            return Err(Error::internal(format!("{id} is not on the air")));
        };
        Ok(
            match p
                .peripheral
                .input_report(report, link.map(|i| self.links[i].mtu))?
            {
                Ok((kind, pdu)) => {
                    let handle = self.links[link.expect("a host to send to")].handle;
                    self.send_acl(handle, &l2cap::frame(l2cap::ATT, &pdu));
                    json!({ "sent": kind })
                }
                Err(why) => json!({ "sent": null, "why": why }),
            },
        )
    }

    /// Put a peripheral in range, advertising from `now`.
    pub fn add_peripheral(&mut self, id: &str, peripheral: Peripheral, now: u64) {
        self.remove_peripheral(id);
        self.air.push(InRange {
            id: id.to_string(),
            peripheral,
            due: now,
            reported: false,
            responded: false,
            delivered: 0,
            advertise: true,
            in_range: true,
        });
    }

    /// Take a peripheral out of range. A connection to it ends as one to a device that went
    /// away does: the supervision timeout runs out (Vol 6 Part B §4.5.2).
    pub fn remove_peripheral(&mut self, id: &str) {
        if let Some(i) = self.links.iter().position(|l| l.peer == id) {
            self.disconnect(i, CONNECTION_TIMEOUT);
        }
        if let Some(i) = self.classic_links.iter().position(|l| l.peer == id) {
            self.classic_disconnect(i, CONNECTION_TIMEOUT);
        }
        self.air.retain(|p| p.id != id);
        self.classic_air.retain(|p| p.id != id);
    }

    /// What the host has had of a peripheral, for its `get`: its scans, and its connection.
    pub fn peripheral_observed(&self, id: &str) -> Option<Value> {
        if let Some(o) = self.classic_observed(id) {
            return Some(o);
        }
        let p = self.air.iter().find(|p| p.id == id)?;
        let link = self.links.iter().find(|l| l.peer == id);
        let mut o = json!({
            "in_range": p.in_range,
            "advertising": link.is_none() && p.advertise && p.in_range,
            "rssi": p.peripheral.rssi(),
            // Whether the host has heard it advertise at all.
            "discovered": p.delivered > 0,
            "reports_delivered": p.delivered,
            "connected": link.is_some(),
        });
        if let Some(l) = link {
            o["mtu"] = json!(l.mtu);
            o["encrypted"] = json!(l.encryption.is_some());
            if let Some(k) = l.encryption {
                o["authenticated"] = json!(k.authenticated);
                o["key_size"] = json!(k.size);
            }
            // In milliseconds: 1.25 ms units, and 10 ms units.
            o["interval_ms"] = json!(f64::from(l.parameters.interval) * 1.25);
            o["supervision_timeout_ms"] = json!(u32::from(l.parameters.timeout) * 10);
        }
        if let (Some(o), Value::Object(g)) = (o.as_object_mut(), p.peripheral.gatt_observed()) {
            o.extend(g);
        }
        o["pairing"] = p.peripheral.pairing_observed();
        if let Some(r) = p.peripheral.output_report() {
            o["output_report"] = json!(r.iter().map(|b| format!("{b:02x}")).collect::<String>());
        }
        Some(o)
    }

    /// The next event for the host (§5.4.4): its code, parameter length and parameters.
    pub fn take_event(&mut self) -> Option<Vec<u8>> {
        self.events.pop_front()
    }

    /// What the host has set the controller to, for `get`.
    pub fn observed(&self) -> Value {
        let s = &self.settings;
        let name_end = s.name.iter().position(|&b| b == 0).unwrap_or(s.name.len());
        json!({
            "resets": self.resets,
            "commands": self.commands,
            "name": String::from_utf8_lossy(&s.name[..name_end]),
            "class_of_device": format!("0x{:02x}{:02x}{:02x}", s.class[2], s.class[1], s.class[0]),
            "inquiry_scan": s.scan_enable & 1 != 0,
            "page_scan": s.scan_enable & 2 != 0,
            "simple_pairing": s.simple_pairing,
            "le": s.le_host,
            "inquiring": s.inquiry_until.is_some(),
            "le_scanning": s.scanning,
            "advertising": s.advertising,
            "connecting": s.connecting.is_some(),
            "connections": self.links.iter().map(|l| &l.peer).chain(self.classic_links.iter().map(|l| &l.peer)).collect::<Vec<_>>(),
            "random_address": s.random_address.map(|a| address_text(&a)),
            "unknown_commands": self.unknown.iter().map(|op| format!("0x{op:04x}")).collect::<Vec<_>>(),
        })
    }

    /// An LE Meta event the host's masks let through: the LE Meta event in Event_Mask (bit
    /// 61), and the subevent in LE_Event_Mask (bit n is subevent n + 1, §7.8.1).
    fn le_event(&mut self, subevent: u8, params: &[u8]) {
        if self.settings.le_event_mask & (1 << (subevent - 1)) == 0 {
            return;
        }
        self.event(EV_LE_META, &[&[subevent][..], params].concat());
    }

    /// An event the host's event mask lets through (§7.3.1: bit n is event code n + 1).
    fn event(&mut self, code: u8, params: &[u8]) {
        if self.settings.event_mask & (1 << (code - 1)) == 0 {
            return;
        }
        self.push_event(code, params);
    }

    fn push_event(&mut self, code: u8, params: &[u8]) {
        let mut e = vec![code, params.len() as u8];
        e.extend_from_slice(params);
        self.events.push_back(e);
    }

    /// The connection with this handle, from a command's first two parameter octets.
    fn link(&self, p: &[u8]) -> Option<usize> {
        let handle = u16::from_le_bytes([p[0], p[1]]);
        self.links.iter().position(|l| l.handle == handle)
    }

    fn answer(&mut self, opcode: u16, p: &[u8], now: u64) -> Reply {
        if let Some(reply) = self.bredr_answer(opcode, p, now) {
            return reply;
        }
        let ok = |rest: &[u8]| {
            let mut r = vec![SUCCESS];
            r.extend_from_slice(rest);
            Reply::Complete(r)
        };
        let fail = |status: u8| Reply::Complete(vec![status]);
        // A command whose parameters are not the length the spec gives it.
        let sized = |n: usize| p.len() == n;
        let s = &mut self.settings;
        match opcode {
            INQUIRY => {
                if !sized(5) || !(0x01..=0x30).contains(&p[3]) {
                    return Reply::Status(INVALID_PARAMETERS);
                }
                if s.inquiry_until.is_some() {
                    return Reply::Status(DISALLOWED);
                }
                // The LAP, the length, and the most responses, which a device in range or two
                // never reaches (§7.1.1).
                s.inquiry_until = Some(now + u64::from(p[3]) * INQUIRY_UNIT_US);
                s.inquiry_started = now;
                s.inquiry_lap = [p[0], p[1], p[2]];
                self.inquiry_started();
                Reply::Status(SUCCESS)
            }
            INQUIRY_CANCEL if sized(0) => {
                if s.inquiry_until.take().is_none() {
                    return fail(DISALLOWED);
                }
                ok(&[])
            }
            READ_DEFAULT_LINK_POLICY if sized(0) => ok(&s.link_policy.to_le_bytes()),
            WRITE_DEFAULT_LINK_POLICY if sized(2) => {
                s.link_policy = u16::from_le_bytes([p[0], p[1]]);
                ok(&[])
            }
            SET_EVENT_MASK if sized(8) => {
                s.event_mask = u64::from_le_bytes(p.try_into().expect("8 bytes"));
                ok(&[])
            }
            // A reset ends every connection with no event (§7.3.2).
            RESET if sized(0) => {
                self.settings = Settings::new(&self.default_name);
                self.resets += 1;
                for link in std::mem::take(&mut self.links) {
                    if let Some(p) = self.air.iter_mut().find(|p| p.id == link.peer) {
                        let (gatt, smp) = p.peripheral.servers();
                        smp.disconnected();
                        gatt.disconnected(smp.bonded());
                        p.due = 0;
                    }
                }
                for link in std::mem::take(&mut self.classic_links) {
                    if let Some(p) = self.classic_air.iter_mut().find(|p| p.id == link.peer) {
                        p.peripheral.disconnected();
                    }
                }
                self.paging = None;
                self.acl_out.clear();
                self.host_holds.clear();
                ok(&[])
            }
            // A filter type, a condition type and a condition of at most seven octets (§7.3.3).
            // Filters only spare the host events, and it takes the ones it would have filtered.
            SET_EVENT_FILTER if (1..=9).contains(&p.len()) => ok(&[]),
            // The controller keeps no link keys: the host keeps them all.
            READ_STORED_LINK_KEY if sized(7) => ok(&[0, 0, 0, 0]),
            DELETE_STORED_LINK_KEY if sized(7) => ok(&[0, 0]),
            WRITE_LOCAL_NAME if sized(NAME_LEN) => {
                s.name = p.to_vec();
                ok(&[])
            }
            READ_LOCAL_NAME if sized(0) => {
                let mut name = s.name.clone();
                name.resize(NAME_LEN, 0);
                ok(&name)
            }
            READ_CONNECTION_ACCEPT_TIMEOUT if sized(0) => ok(&s.accept_timeout.to_le_bytes()),
            WRITE_CONNECTION_ACCEPT_TIMEOUT if sized(2) => {
                s.accept_timeout = u16::from_le_bytes([p[0], p[1]]);
                ok(&[])
            }
            READ_PAGE_TIMEOUT if sized(0) => ok(&s.page_timeout.to_le_bytes()),
            WRITE_PAGE_TIMEOUT if sized(2) => {
                s.page_timeout = u16::from_le_bytes([p[0], p[1]]);
                ok(&[])
            }
            READ_SCAN_ENABLE if sized(0) => ok(&[s.scan_enable]),
            WRITE_SCAN_ENABLE if sized(1) && p[0] <= 3 => {
                s.scan_enable = p[0];
                ok(&[])
            }
            READ_PAGE_SCAN_ACTIVITY if sized(0) => ok(&s.page_scan_activity),
            WRITE_PAGE_SCAN_ACTIVITY if sized(4) => {
                s.page_scan_activity.copy_from_slice(p);
                ok(&[])
            }
            READ_INQUIRY_SCAN_ACTIVITY if sized(0) => ok(&s.inquiry_scan_activity),
            WRITE_INQUIRY_SCAN_ACTIVITY if sized(4) => {
                s.inquiry_scan_activity.copy_from_slice(p);
                ok(&[])
            }
            READ_AUTHENTICATION_ENABLE if sized(0) => ok(&[s.authentication]),
            WRITE_AUTHENTICATION_ENABLE if sized(1) => {
                s.authentication = p[0];
                ok(&[])
            }
            READ_CLASS_OF_DEVICE if sized(0) => ok(&s.class),
            WRITE_CLASS_OF_DEVICE if sized(3) => {
                s.class.copy_from_slice(p);
                ok(&[])
            }
            READ_VOICE_SETTING if sized(0) => ok(&s.voice.to_le_bytes()),
            WRITE_VOICE_SETTING if sized(2) => {
                s.voice = u16::from_le_bytes([p[0], p[1]]);
                ok(&[])
            }
            // Off, ACL, SCO or both. It may change only while there are no connections (§7.3.38).
            SET_CONTROLLER_TO_HOST_FLOW_CONTROL if sized(1) && p[0] <= 3 => {
                if !self.links.is_empty() || !self.classic_links.is_empty() {
                    return fail(DISALLOWED);
                }
                s.host_flow_control = p[0] & 1 == 1;
                ok(&[])
            }
            // The longest ACL and SCO data packet the host takes, then how many of each
            // (§7.3.39). The controller's own packets are never longer than a host's buffers,
            // which hold an L2CAP frame.
            HOST_BUFFER_SIZE if sized(7) => {
                s.host_acl_packets = u16::from_le_bytes([p[3], p[4]]);
                ok(&[])
            }
            // A count of handles, then each with how many of its packets the host is done with.
            HOST_NUMBER_OF_COMPLETED_PACKETS
                if p.first().is_some_and(|&n| sized(1 + 4 * usize::from(n))) =>
            {
                for c in p[1..].chunks_exact(4) {
                    let handle = u16::from_le_bytes([c[0], c[1]]) & 0x0FFF;
                    if let Some((_, held)) = self.host_holds.iter_mut().find(|(h, _)| *h == handle)
                    {
                        *held = held.saturating_sub(u16::from_le_bytes([c[2], c[3]]));
                    }
                }
                Reply::Nothing
            }
            READ_NUMBER_OF_SUPPORTED_IAC if sized(0) => ok(&[SUPPORTED_IAC]),
            READ_CURRENT_IAC_LAP if sized(0) => {
                let mut r = vec![s.iac.len() as u8];
                r.extend(s.iac.iter().flatten());
                ok(&r)
            }
            WRITE_CURRENT_IAC_LAP if !p.is_empty() => {
                let n = p[0];
                if n == 0 || n > SUPPORTED_IAC || p.len() != 1 + 3 * n as usize {
                    return fail(INVALID_PARAMETERS);
                }
                s.iac = p[1..].chunks_exact(3).map(|c| [c[0], c[1], c[2]]).collect();
                ok(&[])
            }
            READ_INQUIRY_SCAN_TYPE if sized(0) => ok(&[s.inquiry_scan_type]),
            WRITE_INQUIRY_SCAN_TYPE if sized(1) && p[0] <= 1 => {
                s.inquiry_scan_type = p[0];
                ok(&[])
            }
            READ_INQUIRY_MODE if sized(0) => ok(&[s.inquiry_mode]),
            WRITE_INQUIRY_MODE if sized(1) && p[0] <= 2 => {
                s.inquiry_mode = p[0];
                ok(&[])
            }
            READ_PAGE_SCAN_TYPE if sized(0) => ok(&[s.page_scan_type]),
            WRITE_PAGE_SCAN_TYPE if sized(1) && p[0] <= 1 => {
                s.page_scan_type = p[0];
                ok(&[])
            }
            READ_EXTENDED_INQUIRY_RESPONSE if sized(0) => {
                let mut r = vec![s.eir.0];
                r.extend_from_slice(&s.eir.1);
                ok(&r)
            }
            WRITE_EXTENDED_INQUIRY_RESPONSE if sized(1 + EIR_LEN) => {
                s.eir = (p[0], p[1..].to_vec());
                ok(&[])
            }
            READ_SIMPLE_PAIRING_MODE if sized(0) => ok(&[s.simple_pairing as u8]),
            // Once on, Secure Simple Pairing stays on until a reset (§7.3.59).
            WRITE_SIMPLE_PAIRING_MODE if sized(1) && p[0] <= 1 => {
                s.simple_pairing |= p[0] == 1;
                ok(&[])
            }
            READ_INQUIRY_RESPONSE_TX_POWER if sized(0) => ok(&[0]),
            // The second octet, simultaneous LE and BR/EDR, is reserved since 4.1 (§7.3.79).
            READ_LE_HOST_SUPPORT if sized(0) => ok(&[s.le_host as u8, 0]),
            WRITE_LE_HOST_SUPPORT if sized(2) && p[0] <= 1 => {
                s.le_host = p[0] == 1;
                ok(&[])
            }
            READ_LOCAL_VERSION if sized(0) => {
                let mut r = vec![VERSION_4_2];
                r.extend_from_slice(&1u16.to_le_bytes());
                r.push(VERSION_4_2);
                r.extend_from_slice(&COMPANY_TESTING.to_le_bytes());
                r.extend_from_slice(&1u16.to_le_bytes());
                ok(&r)
            }
            READ_LOCAL_COMMANDS if sized(0) => ok(&supported_commands()),
            READ_LOCAL_FEATURES if sized(0) => ok(&FEATURES),
            READ_LOCAL_EXTENDED_FEATURES if sized(1) => match p[0] {
                0 => ok(&[&[0, MAX_FEATURES_PAGE][..], &FEATURES].concat()),
                // Page 1 is the host's (Vol 2 Part C §3.3): Secure Simple Pairing (Host
                // Support), bit 64, and LE Supported (Host), bit 65, as the host wrote them.
                1 => ok(&[
                    1,
                    MAX_FEATURES_PAGE,
                    s.simple_pairing as u8 | (s.le_host as u8) << 1,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                ]),
                _ => fail(INVALID_PARAMETERS),
            },
            READ_BUFFER_SIZE if sized(0) => {
                let mut r = ACL_MTU.to_le_bytes().to_vec();
                r.push(SCO_MTU);
                r.extend_from_slice(&ACL_PACKETS.to_le_bytes());
                r.extend_from_slice(&SCO_PACKETS.to_le_bytes());
                ok(&r)
            }
            // HCI carries an address least significant octet first (§5.2).
            READ_BD_ADDR if sized(0) => ok(&reversed(self.address)),
            LE_SET_EVENT_MASK if sized(8) => {
                s.le_event_mask = u64::from_le_bytes(p.try_into().expect("8 bytes"));
                ok(&[])
            }
            LE_READ_BUFFER_SIZE if sized(0) => {
                let mut r = LE_ACL_MTU.to_le_bytes().to_vec();
                r.push(LE_ACL_PACKETS);
                ok(&r)
            }
            LE_READ_LOCAL_FEATURES if sized(0) => ok(&LE_FEATURES),
            // A new random address while advertising or scanning is disallowed (§7.8.4).
            LE_SET_RANDOM_ADDRESS if sized(6) => {
                if s.advertising || s.scanning {
                    return fail(DISALLOWED);
                }
                s.random_address = Some(reversed(p.try_into().expect("6 bytes")));
                ok(&[])
            }
            LE_SET_ADVERTISING_PARAMETERS if sized(15) => {
                if s.advertising {
                    return fail(DISALLOWED);
                }
                s.advertising_parameters = p.to_vec();
                ok(&[])
            }
            LE_READ_ADVERTISING_TX_POWER if sized(0) => ok(&[0]),
            // The data's length, then 31 octets (§7.8.7, §7.8.8). No
            // other central is on the air to scan for it.
            LE_SET_ADVERTISING_DATA | LE_SET_SCAN_RESPONSE_DATA if sized(32) && p[0] <= 31 => {
                ok(&[])
            }
            LE_SET_ADVERTISING_ENABLE if sized(1) && p[0] <= 1 => {
                // Advertising from a random address needs one set first (§7.8.9). The own
                // address type is octet 5 of the advertising parameters (§7.8.5).
                let random = s.advertising_parameters.get(5).is_some_and(|t| t & 1 == 1);
                if p[0] == 1 && random && s.random_address.is_none() {
                    return fail(INVALID_PARAMETERS);
                }
                s.advertising = p[0] == 1;
                ok(&[])
            }
            // Type, interval, window, own address type, filter policy (§7.8.10).
            LE_SET_SCAN_PARAMETERS if sized(7) && p[0] <= 1 => {
                if s.scanning {
                    return fail(DISALLOWED);
                }
                s.active_scan = p[0] == 1;
                s.accept_list_only = p[6] & 1 == 1;
                ok(&[])
            }
            LE_SET_SCAN_ENABLE if sized(2) && p[0] <= 1 && p[1] <= 1 => {
                // A scan starting afresh reports every device again, starting now.
                if p[0] == 1 && !s.scanning {
                    for r in &mut self.air {
                        (r.reported, r.responded, r.due) = (false, false, now);
                    }
                }
                s.scanning = p[0] == 1;
                s.filter_duplicates = p[1] == 1;
                ok(&[])
            }
            LE_READ_ACCEPT_LIST_SIZE if sized(0) => ok(&[ACCEPT_LIST_SIZE as u8]),
            LE_CLEAR_ACCEPT_LIST if sized(0) => {
                s.accept_list.clear();
                ok(&[])
            }
            LE_ADD_TO_ACCEPT_LIST if sized(7) => {
                let entry = (p[0], reversed(p[1..].try_into().expect("6 bytes")));
                if !s.accept_list.contains(&entry) {
                    if s.accept_list.len() == ACCEPT_LIST_SIZE {
                        return fail(MEMORY_EXCEEDED);
                    }
                    s.accept_list.push(entry);
                }
                ok(&[])
            }
            LE_REMOVE_FROM_ACCEPT_LIST if sized(7) => {
                let entry = (p[0], reversed(p[1..].try_into().expect("6 bytes")));
                s.accept_list.retain(|e| *e != entry);
                ok(&[])
            }
            LE_RAND if sized(0) => {
                let mut x = self.rng;
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                self.rng = x;
                ok(&x.to_le_bytes())
            }
            LE_READ_SUPPORTED_STATES if sized(0) => ok(&LE_STATES),
            // A key and a block, least significant octet first: the block encrypted with AES-128
            // (§7.8.22).
            LE_ENCRYPT if sized(32) => ok(&crypto::e(
                p[..16].try_into().expect("16"),
                p[16..].try_into().expect("16"),
            )),
            // A handle, Rand, EDIV and the LTK (§7.8.24). The Encryption Change or Key Refresh
            // Complete event comes after the Command Status.
            LE_ENABLE_ENCRYPTION if sized(28) => {
                let Some(i) = self.link(p) else {
                    return Reply::Status(UNKNOWN_CONNECTION);
                };
                self.encrypt(
                    i,
                    u16::from_le_bytes([p[10], p[11]]),
                    p[2..10].try_into().expect("8"),
                    p[12..].try_into().expect("16"),
                );
                Reply::Status(SUCCESS)
            }
            // An LE connection's signal strength in dBm (§7.5.4).
            READ_RSSI if sized(2) => {
                let Some(i) = self.link(p) else {
                    return Reply::Complete(vec![UNKNOWN_CONNECTION, p[0], p[1], 0]);
                };
                let rssi = self
                    .air
                    .iter()
                    .find(|a| a.id == self.links[i].peer)
                    .map_or(0, |a| a.peripheral.rssi());
                ok(&[p[0], p[1], rssi as u8])
            }
            // The size of the key the link is encrypted with, in octets (§7.5.7).
            READ_ENCRYPTION_KEY_SIZE if sized(2) => {
                if let Some(i) = self.classic_link(p) {
                    // E0 with a full-size key.
                    return if self.classic_links[i].encrypted {
                        ok(&[p[0], p[1], 16])
                    } else {
                        Reply::Complete(vec![DISALLOWED, p[0], p[1], 0])
                    };
                }
                let Some(i) = self.link(p) else {
                    return Reply::Complete(vec![UNKNOWN_CONNECTION, p[0], p[1], 0]);
                };
                match self.links[i].encryption {
                    Some(k) => ok(&[p[0], p[1], k.size]),
                    None => Reply::Complete(vec![DISALLOWED, p[0], p[1], 0]),
                }
            }
            // Scan interval and window, filter policy, peer address type and address, own
            // address type, then the connection's parameters and CE lengths (§7.8.12).
            LE_CREATE_CONNECTION if sized(25) && p[4] <= 1 => {
                if s.connecting.is_some() {
                    return Reply::Status(DISALLOWED);
                }
                let Some(parameters) = Parameters::parse(&p[13..21]) else {
                    return Reply::Status(INVALID_PARAMETERS);
                };
                let peer = (p[5], reversed(p[6..12].try_into().expect("6 bytes")));
                // One connection to a device at a time (§7.8.12). An accept list may name others.
                if p[4] == 0
                    && self.links.iter().any(|l| {
                        self.air
                            .iter()
                            .any(|a| a.id == l.peer && a.peripheral.address() == peer.1)
                    })
                {
                    return Reply::Status(CONNECTION_ALREADY_EXISTS);
                }
                s.connecting = Some(Connecting {
                    accept_list: p[4] == 1,
                    peer,
                    parameters,
                    own_type: p[12],
                });
                Reply::Status(SUCCESS)
            }
            // Cancelled, the connection completes with Unknown Connection Identifier (§7.8.13).
            LE_CREATE_CONNECTION_CANCEL if sized(0) => {
                let Some(c) = s.connecting.take() else {
                    return fail(DISALLOWED);
                };
                let mut e = vec![UNKNOWN_CONNECTION, 0, 0, CENTRAL, c.peer.0];
                e.extend_from_slice(&reversed(c.peer.1));
                e.extend_from_slice(&[0; 7]);
                self.le_event(LE_CONNECTION_COMPLETE, &e);
                ok(&[])
            }
            DISCONNECT if sized(3) => {
                if let Some(i) = self.sco_link(p) {
                    self.sco_disconnect(i, LOCAL_HOST_TERMINATED);
                    return Reply::Status(SUCCESS);
                }
                if let Some(i) = self.classic_link(p) {
                    self.classic_disconnect(i, LOCAL_HOST_TERMINATED);
                    return Reply::Status(SUCCESS);
                }
                let Some(i) = self.link(p) else {
                    return Reply::Status(UNKNOWN_CONNECTION);
                };
                self.disconnect(i, LOCAL_HOST_TERMINATED);
                Reply::Status(SUCCESS)
            }
            // The peripheral's version: 4.2, from the testing company, as the adapter's.
            READ_REMOTE_VERSION if sized(2) => {
                if self.link(p).is_none() && self.classic_link(p).is_none() {
                    return Reply::Status(UNKNOWN_CONNECTION);
                }
                let mut e = vec![SUCCESS, p[0], p[1], VERSION_4_2];
                e.extend_from_slice(&COMPANY_TESTING.to_le_bytes());
                e.extend_from_slice(&1u16.to_le_bytes());
                self.event(EV_REMOTE_VERSION, &e);
                Reply::Status(SUCCESS)
            }
            // The host must leave at least two channels, and bits 37 to 39 are reserved (§7.8.19).
            LE_SET_HOST_CHANNEL_CLASSIFICATION
                if sized(5)
                    && p[4] & 0xE0 == 0
                    && p.iter().map(|b| b.count_ones()).sum::<u32>() >= 2 =>
            {
                s.le_channels.copy_from_slice(p);
                ok(&[])
            }
            // A connection uses every channel the host has not ruled out: there is no
            // interference to avoid (§7.8.20). Windows reads it before it uses a connection.
            LE_READ_CHANNEL_MAP if sized(2) => {
                let channels = s.le_channels;
                match self.link(p) {
                    Some(_) => ok(&[&p[..2], &channels].concat()),
                    None => Reply::Complete(vec![UNKNOWN_CONNECTION, p[0], p[1], 0, 0, 0, 0, 0]),
                }
            }
            // The peripheral's LE features are the adapter's.
            LE_READ_REMOTE_FEATURES if sized(2) => {
                if self.link(p).is_none() {
                    return Reply::Status(UNKNOWN_CONNECTION);
                }
                self.le_event(
                    LE_REMOTE_FEATURES_COMPLETE,
                    &[&[SUCCESS, p[0], p[1]][..], &LE_FEATURES].concat(),
                );
                Reply::Status(SUCCESS)
            }
            // A handle, the new parameters, and CE lengths (§7.8.18). The peripheral takes them.
            LE_CONNECTION_UPDATE if sized(14) => {
                let Some(i) = self.link(p) else {
                    return Reply::Status(UNKNOWN_CONNECTION);
                };
                let Some(parameters) = Parameters::parse(&p[2..10]) else {
                    return Reply::Status(INVALID_PARAMETERS);
                };
                self.links[i].parameters = parameters;
                let mut e = vec![SUCCESS, p[0], p[1]];
                e.extend(parameters.bytes());
                self.le_event(LE_CONNECTION_UPDATE_COMPLETE, &e);
                Reply::Status(SUCCESS)
            }
            _ if COMMANDS.iter().any(|&(c, _, _)| c == opcode) || opcode == READ_LOCAL_COMMANDS => {
                fail(INVALID_PARAMETERS)
            }
            _ => {
                if self.unknown.len() < MAX_UNKNOWN && !self.unknown.contains(&opcode) {
                    self.unknown.push(opcode);
                }
                fail(UNKNOWN_COMMAND)
            }
        }
    }
}

/// The Supported Commands bitmap: 64 octets (§7.4.2).
fn supported_commands() -> [u8; 64] {
    let mut bits = [0u8; 64];
    for &(_, octet, bit) in COMMANDS {
        bits[octet as usize] |= 1 << bit;
    }
    bits
}

/// One LE Advertising Report (§7.7.65.2) of one device: its event type, a random address,
/// the data and its signal strength.
fn report(kind: u8, peripheral: &Peripheral, data: &[u8]) -> Vec<u8> {
    let mut r = vec![1, kind, RANDOM_ADDRESS];
    r.extend_from_slice(&reversed(peripheral.address()));
    r.push(data.len() as u8);
    r.extend_from_slice(data);
    r.push(peripheral.rssi() as u8);
    r
}

fn reversed(mut a: [u8; 6]) -> [u8; 6] {
    a.reverse();
    a
}

#[cfg(test)]
mod tests {
    use super::*;

    fn controller() -> HciController {
        HciController::new("agent-hardware Bluetooth", "AH0001-bt1")
    }

    /// Send `opcode` with `params` and return the one event it answers with.
    fn send(c: &mut HciController, opcode: u16, params: &[u8]) -> Vec<u8> {
        let mut packet = opcode.to_le_bytes().to_vec();
        packet.push(params.len() as u8);
        packet.extend_from_slice(params);
        c.command(&packet, 0);
        let event = c.take_event().expect("an event");
        assert!(c.take_event().is_none(), "one event per command");
        event
    }

    /// The return parameters of a Command Complete for `opcode`, status first.
    fn complete(c: &mut HciController, opcode: u16, params: &[u8]) -> Vec<u8> {
        let e = send(c, opcode, params);
        assert_eq!(e[0], EV_COMMAND_COMPLETE);
        assert_eq!(e[1] as usize, e.len() - 2);
        assert_eq!(e[2], 1, "one command may be sent next");
        assert_eq!(u16::from_le_bytes([e[3], e[4]]), opcode);
        e[5..].to_vec()
    }

    #[test]
    fn every_listed_command_is_answered() {
        let mut c = controller();
        let mut seen = std::collections::BTreeSet::new();
        for &(opcode, octet, bit) in COMMANDS {
            assert!(
                seen.insert((octet, bit)),
                "two commands at octet {octet} bit {bit}"
            );
            // Too long for any of them: each must know it, and say the parameters are wrong.
            let r = send(&mut c, opcode, &[0xEE; 250]);
            let status = if r[0] == EV_COMMAND_STATUS {
                r[2]
            } else {
                r[5]
            };
            assert_eq!(status, INVALID_PARAMETERS, "opcode 0x{opcode:04x}");
        }
        assert_eq!(c.observed()["unknown_commands"], json!([]));
    }

    #[test]
    fn the_bitmap_names_the_listed_commands() {
        let mut c = controller();
        let r = complete(&mut c, READ_LOCAL_COMMANDS, &[]);
        assert_eq!(r.len(), 65);
        assert_eq!(r[0], SUCCESS);
        // Reset is octet 5 bit 7, LE Set Scan Enable octet 26 bit 3 (§6.27).
        assert_ne!(r[1 + 5] & 0x80, 0);
        assert_ne!(r[1 + 26] & 0x08, 0);
        assert_eq!(
            r[1..].iter().map(|b| b.count_ones()).sum::<u32>() as usize,
            COMMANDS.len()
        );
    }

    #[test]
    fn an_unknown_command_is_said_to_be_unknown() {
        let mut c = controller();
        assert_eq!(complete(&mut c, op(0x3F, 0x0001), &[]), [UNKNOWN_COMMAND]);
        assert_eq!(c.observed()["unknown_commands"], json!(["0xfc01"]));
    }

    #[test]
    fn version_and_address() {
        let mut c = controller();
        let v = complete(&mut c, READ_LOCAL_VERSION, &[]);
        assert_eq!(
            v,
            [SUCCESS, VERSION_4_2, 1, 0, VERSION_4_2, 0xFF, 0xFF, 1, 0]
        );
        let a = complete(&mut c, READ_BD_ADDR, &[]);
        let mut wire = c.address();
        wire.reverse();
        assert_eq!(a[1..], wire);
    }

    #[test]
    fn reset_puts_back_what_the_host_wrote() {
        let mut c = controller();
        let mut name = b"host name".to_vec();
        name.resize(NAME_LEN, 0);
        assert_eq!(complete(&mut c, WRITE_LOCAL_NAME, &name), [SUCCESS]);
        assert_eq!(complete(&mut c, WRITE_SCAN_ENABLE, &[3]), [SUCCESS]);
        assert_eq!(c.observed()["name"], "host name");
        assert_eq!(c.observed()["page_scan"], true);
        assert_eq!(complete(&mut c, RESET, &[]), [SUCCESS]);
        assert_eq!(c.observed()["name"], "agent-hardware Bluetooth");
        assert_eq!(c.observed()["page_scan"], false);
        assert_eq!(c.observed()["resets"], 1);
    }

    #[test]
    fn host_features_follow_what_the_host_wrote() {
        let mut c = controller();
        assert_eq!(complete(&mut c, READ_LOCAL_EXTENDED_FEATURES, &[1])[3], 0);
        complete(&mut c, WRITE_SIMPLE_PAIRING_MODE, &[1]);
        complete(&mut c, WRITE_LE_HOST_SUPPORT, &[1, 0]);
        assert_eq!(
            complete(&mut c, READ_LOCAL_EXTENDED_FEATURES, &[1])[3],
            0b11
        );
        assert_eq!(
            complete(&mut c, READ_LOCAL_EXTENDED_FEATURES, &[0])[3..],
            FEATURES
        );
    }

    #[test]
    fn an_inquiry_finds_nobody_and_ends_on_time() {
        let mut c = controller();
        // GIAC, 2 units (2.56 s), unlimited responses.
        let mut packet = INQUIRY.to_le_bytes().to_vec();
        packet.extend_from_slice(&[5, 0x33, 0x8B, 0x9E, 2, 0]);
        c.command(&packet, 1_000);
        assert_eq!(
            c.take_event().unwrap(),
            [EV_COMMAND_STATUS, 4, SUCCESS, 1, 0x01, 0x04]
        );
        c.tick(1_000 + 2 * INQUIRY_UNIT_US - 1);
        assert!(c.take_event().is_none());
        c.tick(1_000 + 2 * INQUIRY_UNIT_US);
        assert_eq!(c.take_event().unwrap(), [EV_INQUIRY_COMPLETE, 1, SUCCESS]);
        assert_eq!(c.observed()["inquiring"], false);
    }

    #[test]
    fn a_cancelled_inquiry_sends_no_complete() {
        let mut c = controller();
        let mut packet = INQUIRY.to_le_bytes().to_vec();
        packet.extend_from_slice(&[5, 0x33, 0x8B, 0x9E, 2, 0]);
        c.command(&packet, 0);
        c.take_event();
        assert_eq!(complete(&mut c, INQUIRY_CANCEL, &[]), [SUCCESS]);
        c.tick(10 * INQUIRY_UNIT_US);
        assert!(c.take_event().is_none());
        assert_eq!(complete(&mut c, INQUIRY_CANCEL, &[]), [DISALLOWED]);
    }

    #[test]
    fn scan_parameters_are_refused_while_scanning() {
        let mut c = controller();
        assert_eq!(complete(&mut c, LE_SET_SCAN_ENABLE, &[1, 0]), [SUCCESS]);
        assert_eq!(
            complete(&mut c, LE_SET_SCAN_PARAMETERS, &[1, 0x10, 0, 0x10, 0, 0, 0]),
            [DISALLOWED]
        );
        assert_eq!(c.observed()["le_scanning"], true);
    }

    #[test]
    fn the_accept_list_has_room_for_eight() {
        let mut c = controller();
        for i in 0..ACCEPT_LIST_SIZE as u8 {
            assert_eq!(
                complete(&mut c, LE_ADD_TO_ACCEPT_LIST, &[0, i, 0, 0, 0, 0, 0]),
                [SUCCESS]
            );
        }
        assert_eq!(
            complete(&mut c, LE_ADD_TO_ACCEPT_LIST, &[0, 9, 0, 0, 0, 0, 0]),
            [MEMORY_EXCEEDED]
        );
        assert_eq!(
            complete(&mut c, LE_ADD_TO_ACCEPT_LIST, &[0, 0, 0, 0, 0, 0, 0]),
            [SUCCESS],
            "already there"
        );
    }

    /// LE Set Event Mask and Set Event Mask as BlueZ leaves them: LE Meta and the LE
    /// Advertising Report let through.
    fn unmask_le(c: &mut HciController) {
        complete(
            c,
            SET_EVENT_MASK,
            &(DEFAULT_EVENT_MASK | 1 << 61).to_le_bytes(),
        );
        complete(c, LE_SET_EVENT_MASK, &0x1Fu64.to_le_bytes());
    }

    fn heart_rate() -> Peripheral {
        let spec = crate::GattSpec::preset("heart-rate").unwrap();
        Peripheral::new(
            &spec,
            "agent-hardware Heart Rate",
            "AH0001-ble1",
            Default::default(),
        )
        .unwrap()
    }

    /// Scan with `active` and `duplicates` filtering, from time 0.
    fn scan(c: &mut HciController, active: bool, duplicates: bool) {
        complete(
            c,
            LE_SET_SCAN_PARAMETERS,
            &[active as u8, 0x10, 0, 0x10, 0, 0, 0],
        );
        complete(c, LE_SET_SCAN_ENABLE, &[1, duplicates as u8]);
    }

    fn reports(c: &mut HciController) -> Vec<Vec<u8>> {
        std::iter::from_fn(|| c.take_event()).collect()
    }

    #[test]
    fn an_active_scan_reports_advertising_and_the_scan_response() {
        let mut c = controller();
        unmask_le(&mut c);
        c.add_peripheral("ble1", heart_rate(), 0);
        scan(&mut c, true, true);
        c.tick(0);
        let r = reports(&mut c);
        assert_eq!(r.len(), 2);
        let p = heart_rate();
        let mut address = p.address();
        address.reverse();
        // LE Meta, subevent 2, one report, ADV_IND from a random address, the data, RSSI.
        assert_eq!(
            &r[0][..5],
            &[
                EV_LE_META,
                (r[0].len() - 2) as u8,
                LE_ADVERTISING_REPORT,
                1,
                ADV_IND
            ]
        );
        assert_eq!(r[0][5], RANDOM_ADDRESS);
        assert_eq!(&r[0][6..12], &address);
        assert_eq!(r[0][12] as usize, p.advertising_data().len());
        assert_eq!(
            &r[0][13..13 + p.advertising_data().len()],
            p.advertising_data()
        );
        assert_eq!(*r[0].last().unwrap() as i8, p.rssi());
        assert_eq!(r[1][4], SCAN_RSP);
        assert_eq!(c.peripheral_observed("ble1").unwrap()["discovered"], true);
    }

    #[test]
    fn a_scan_that_filters_duplicates_reports_each_device_once() {
        let mut c = controller();
        unmask_le(&mut c);
        c.add_peripheral("ble1", heart_rate(), 0);
        scan(&mut c, false, true);
        c.tick(0);
        assert_eq!(
            reports(&mut c).len(),
            1,
            "a passive scan asks for no scan response"
        );
        c.tick(ADVERTISING_INTERVAL_US);
        assert!(reports(&mut c).is_empty());
        // Scanning again starts over.
        complete(&mut c, LE_SET_SCAN_ENABLE, &[0, 0]);
        complete(&mut c, LE_SET_SCAN_ENABLE, &[1, 1]);
        c.tick(2 * ADVERTISING_INTERVAL_US);
        assert_eq!(reports(&mut c).len(), 1);
    }

    #[test]
    fn without_filtering_a_device_is_reported_each_interval() {
        let mut c = controller();
        unmask_le(&mut c);
        c.add_peripheral("ble1", heart_rate(), 0);
        scan(&mut c, false, false);
        c.tick(0);
        c.tick(ADVERTISING_INTERVAL_US / 2);
        c.tick(ADVERTISING_INTERVAL_US);
        assert_eq!(reports(&mut c).len(), 2);
        assert_eq!(
            c.peripheral_observed("ble1").unwrap()["reports_delivered"],
            2
        );
    }

    #[test]
    fn nothing_is_reported_without_a_scan_or_after_the_device_goes() {
        let mut c = controller();
        unmask_le(&mut c);
        c.add_peripheral("ble1", heart_rate(), 0);
        c.tick(0);
        assert!(reports(&mut c).is_empty(), "no scan");
        c.remove_peripheral("ble1");
        scan(&mut c, true, false);
        c.tick(0);
        assert!(reports(&mut c).is_empty());
        assert!(c.peripheral_observed("ble1").is_none());
    }

    #[test]
    fn an_accept_list_scan_reports_only_listed_devices() {
        let mut c = controller();
        unmask_le(&mut c);
        c.add_peripheral("ble1", heart_rate(), 0);
        complete(&mut c, LE_SET_SCAN_PARAMETERS, &[0, 0x10, 0, 0x10, 0, 0, 1]);
        complete(&mut c, LE_SET_SCAN_ENABLE, &[1, 0]);
        c.tick(0);
        assert!(reports(&mut c).is_empty());
        complete(&mut c, LE_SET_SCAN_ENABLE, &[0, 0]);
        let mut entry = vec![RANDOM_ADDRESS];
        entry.extend(reversed(heart_rate().address()));
        complete(&mut c, LE_ADD_TO_ACCEPT_LIST, &entry);
        complete(&mut c, LE_SET_SCAN_ENABLE, &[1, 0]);
        c.tick(ADVERTISING_INTERVAL_US);
        assert_eq!(reports(&mut c).len(), 1);
    }

    /// LE Create Connection to `address`: a 30 ms interval, no latency, a 4 s timeout.
    fn create_connection(c: &mut HciController, address: [u8; 6]) -> Vec<u8> {
        let mut p = vec![0x60, 0, 0x60, 0, 0, RANDOM_ADDRESS];
        p.extend(reversed(address));
        p.push(0);
        p.extend_from_slice(&[0x18, 0, 0x28, 0, 0, 0, 0x90, 0x01, 0, 0, 0, 0]);
        let mut packet = LE_CREATE_CONNECTION.to_le_bytes().to_vec();
        packet.push(p.len() as u8);
        packet.extend(p);
        c.command(&packet, 0);
        c.take_event().unwrap()
    }

    /// A controller connected to the heart rate sensor, its events taken; returns the handle.
    fn connected() -> (HciController, u16) {
        let mut c = controller();
        unmask_le(&mut c);
        c.add_peripheral("ble1", heart_rate(), 0);
        let status = create_connection(&mut c, heart_rate().address());
        assert_eq!(status, [EV_COMMAND_STATUS, 4, SUCCESS, 1, 0x0D, 0x20]);
        c.tick(0);
        let e = c.take_event().expect("LE Connection Complete");
        assert_eq!(&e[2..6], &[LE_CONNECTION_COMPLETE, SUCCESS, 1, 0]);
        assert_eq!(&e[6..8], &[CENTRAL, RANDOM_ADDRESS]);
        assert_eq!(
            &e[14..20],
            &[0x18, 0, 0, 0, 0x90, 0x01],
            "the minimum interval, the latency and the timeout"
        );
        (c, u16::from_le_bytes([e[4], e[5]]))
    }

    fn acl(handle: u16, pb: u16, data: &[u8]) -> Vec<u8> {
        let mut packet = (handle | pb << 12).to_le_bytes().to_vec();
        packet.extend_from_slice(&(data.len() as u16).to_le_bytes());
        packet.extend_from_slice(data);
        packet
    }

    #[test]
    fn a_host_connects_and_the_peripheral_stops_advertising() {
        let (mut c, _) = connected();
        scan(&mut c, true, false);
        reports(&mut c);
        c.tick(ADVERTISING_INTERVAL_US);
        assert!(reports(&mut c).is_empty());
        let o = c.peripheral_observed("ble1").unwrap();
        assert_eq!(
            (
                o["connected"].clone(),
                o["advertising"].clone(),
                o["mtu"].clone()
            ),
            (json!(true), json!(false), json!(23))
        );
        assert_eq!(c.observed()["connections"], json!(["ble1"]));
    }

    #[test]
    fn att_goes_both_ways_over_acl() {
        let (mut c, handle) = connected();
        // Exchange MTU, in an L2CAP frame on the ATT channel, in two fragments.
        let frame = l2cap::frame(l2cap::ATT, &[0x02, 0x00, 0x02]);
        c.acl(&acl(handle, 0b00, &frame[..3]));
        assert!(c.take_acl().is_none(), "half a frame");
        c.acl(&acl(handle, PB_CONTINUING, &frame[3..]));
        // Each packet's buffer comes back free.
        assert_eq!(
            reports(&mut c),
            [
                vec![EV_COMPLETED_PACKETS, 5, 1, 1, 0, 1, 0],
                vec![EV_COMPLETED_PACKETS, 5, 1, 1, 0, 1, 0]
            ]
        );
        assert_eq!(
            c.take_acl().unwrap(),
            acl(handle, PB_FIRST, &l2cap::frame(l2cap::ATT, &[0x03, 247, 0]))
        );
        assert_eq!(c.peripheral_observed("ble1").unwrap()["mtu"], 247);
        // Data for another handle goes nowhere.
        c.acl(&acl(handle + 1, 0b00, &frame));
        assert!(c.take_event().is_none() && c.take_acl().is_none());
    }

    #[test]
    fn the_host_disconnects_and_the_peripheral_advertises_again() {
        let (mut c, handle) = connected();
        let mut packet = DISCONNECT.to_le_bytes().to_vec();
        packet.extend_from_slice(&[3, handle as u8, 0, 0x13]);
        c.command(&packet, 0);
        let [lo, hi] = handle.to_le_bytes();
        assert_eq!(
            reports(&mut c),
            [
                vec![EV_COMMAND_STATUS, 4, SUCCESS, 1, 0x06, 0x04],
                vec![
                    EV_DISCONNECTION_COMPLETE,
                    4,
                    SUCCESS,
                    lo,
                    hi,
                    LOCAL_HOST_TERMINATED
                ]
            ]
        );
        scan(&mut c, false, false);
        reports(&mut c);
        c.tick(ADVERTISING_INTERVAL_US);
        assert_eq!(reports(&mut c).len(), 1);
        c.command(&packet, 0);
        assert_eq!(c.take_event().unwrap()[2], UNKNOWN_CONNECTION);
    }

    #[test]
    fn unplugging_a_connected_peripheral_times_the_connection_out() {
        let (mut c, _) = connected();
        c.remove_peripheral("ble1");
        assert_eq!(c.take_event().unwrap()[5], CONNECTION_TIMEOUT);
    }

    #[test]
    fn a_cancelled_connection_completes_with_unknown_connection() {
        let mut c = controller();
        unmask_le(&mut c);
        create_connection(&mut c, heart_rate().address());
        c.command(&[0x0E, 0x20, 0], 0);
        let e = reports(&mut c);
        assert_eq!(
            e[0],
            [EV_COMMAND_COMPLETE, 4, 1, 0x0E, 0x20, SUCCESS],
            "Command Complete first"
        );
        assert_eq!(&e[1][2..4], &[LE_CONNECTION_COMPLETE, UNKNOWN_CONNECTION]);
        assert_eq!(
            complete(&mut c, LE_CREATE_CONNECTION_CANCEL, &[]),
            [DISALLOWED]
        );
    }

    #[test]
    fn remote_version_and_features_are_read() {
        let (mut c, handle) = connected();
        let [lo, hi] = handle.to_le_bytes();
        c.command(&[0x1D, 0x04, 2, lo, hi], 0);
        let e = reports(&mut c);
        assert_eq!(
            e[1],
            [
                EV_REMOTE_VERSION,
                8,
                SUCCESS,
                lo,
                hi,
                VERSION_4_2,
                0xFF,
                0xFF,
                1,
                0
            ]
        );
        c.command(&[0x16, 0x20, 2, lo, hi], 0);
        assert_eq!(reports(&mut c)[1][2], LE_REMOTE_FEATURES_COMPLETE);
    }

    fn ble(c: &mut HciController, words: &str) -> Result<Value> {
        let command =
            BleCommand::parse(&words.split(' ').map(String::from).collect::<Vec<_>>()).unwrap();
        c.peripheral_command("ble1", &command)
    }

    #[test]
    fn a_notification_goes_to_a_subscribed_host() {
        let (mut c, handle) = connected();
        assert_eq!(
            ble(&mut c, "notify 2a37 0050").unwrap(),
            json!({ "sent": null, "why": "the host has not subscribed to 2a37" })
        );
        // The host writes the Heart Rate Measurement's configuration (handle 18): notify.
        c.acl(&acl(
            handle,
            0b00,
            &l2cap::frame(l2cap::ATT, &[0x12, 18, 0, 1, 0]),
        ));
        reports(&mut c);
        c.take_acl();
        assert_eq!(
            ble(&mut c, "notify 2a37 0048").unwrap(),
            json!({ "sent": "notification" })
        );
        assert_eq!(
            c.take_acl().unwrap(),
            acl(
                handle,
                PB_FIRST,
                &l2cap::frame(l2cap::ATT, &[0x1B, 17, 0, 0x00, 0x48])
            )
        );
        assert!(
            ble(&mut c, "notify 2a38").is_err(),
            "Body Sensor Location does not notify"
        );
    }

    #[test]
    fn the_peripheral_disconnects() {
        let (mut c, handle) = connected();
        ble(&mut c, "disconnect").unwrap();
        let [lo, hi] = handle.to_le_bytes();
        assert_eq!(
            c.take_event().unwrap(),
            [
                EV_DISCONNECTION_COMPLETE,
                4,
                SUCCESS,
                lo,
                hi,
                REMOTE_USER_TERMINATED
            ]
        );
        assert!(ble(&mut c, "disconnect").is_err(), "not connected");
    }

    #[test]
    fn out_of_range_it_times_out_and_is_not_heard() {
        let (mut c, _) = connected();
        ble(&mut c, "range out").unwrap();
        assert_eq!(c.take_event().unwrap()[5], CONNECTION_TIMEOUT);
        scan(&mut c, false, false);
        reports(&mut c);
        c.tick(ADVERTISING_INTERVAL_US);
        assert!(reports(&mut c).is_empty());
        ble(&mut c, "range in").unwrap();
        c.tick(ADVERTISING_INTERVAL_US);
        assert_eq!(reports(&mut c).len(), 1);
    }

    #[test]
    fn advertising_stops_and_rssi_changes() {
        let mut c = controller();
        unmask_le(&mut c);
        c.add_peripheral("ble1", heart_rate(), 0);
        scan(&mut c, false, false);
        ble(&mut c, "advertise off").unwrap();
        c.tick(0);
        assert!(reports(&mut c).is_empty());
        ble(&mut c, "advertise on").unwrap();
        ble(&mut c, "rssi -80").unwrap();
        c.tick(1);
        assert_eq!(*reports(&mut c)[0].last().unwrap() as i8, -80);
    }

    #[test]
    fn reports_wait_for_the_le_meta_event_to_be_unmasked() {
        let mut c = controller();
        c.add_peripheral("ble1", heart_rate(), 0);
        scan(&mut c, false, false);
        c.tick(0);
        assert!(
            reports(&mut c).is_empty(),
            "the default event mask leaves LE Meta out"
        );
    }

    #[test]
    fn a_masked_event_is_not_sent() {
        let mut c = controller();
        complete(&mut c, SET_EVENT_MASK, &[0; 8]);
        let mut packet = INQUIRY.to_le_bytes().to_vec();
        packet.extend_from_slice(&[5, 0x33, 0x8B, 0x9E, 1, 0]);
        c.command(&packet, 0);
        c.take_event();
        c.tick(INQUIRY_UNIT_US);
        assert!(c.take_event().is_none());
    }

    /// An SMP PDU from the host, and the peripheral's answers.
    fn smp(c: &mut HciController, handle: u16, pdu: &[u8]) -> Vec<Vec<u8>> {
        c.acl(&acl(handle, PB_FIRST, &l2cap::frame(l2cap::SMP, pdu)));
        // Number Of Completed Packets.
        reports(c);
        std::iter::from_fn(|| c.take_acl())
            .map(|packet| {
                assert_eq!(
                    &packet[6..8],
                    &l2cap::SMP.to_le_bytes(),
                    "on the SMP channel"
                );
                packet[8..].to_vec()
            })
            .collect()
    }

    fn enable_encryption(
        c: &mut HciController,
        handle: u16,
        ediv: u16,
        rand: [u8; 8],
        ltk: [u8; 16],
    ) -> Vec<Vec<u8>> {
        let mut p = handle.to_le_bytes().to_vec();
        p.extend_from_slice(&rand);
        p.extend_from_slice(&ediv.to_le_bytes());
        p.extend_from_slice(&ltk);
        let mut packet = LE_ENABLE_ENCRYPTION.to_le_bytes().to_vec();
        packet.push(p.len() as u8);
        packet.extend(p);
        c.command(&packet, 0);
        let mut events = reports(c);
        assert_eq!(events.remove(0)[..3], [EV_COMMAND_STATUS, 4, SUCCESS]);
        events
    }

    /// Legacy Just Works, bonding: the host's side, as BlueZ takes it. Returns the LTK the
    /// peripheral distributed, with its EDIV and Rand.
    fn pair_legacy(c: &mut HciController, handle: u16) -> ([u8; 16], u16, [u8; 8]) {
        let preq = [0x01, 0x03, 0, 0x01, 16, 0, 0x01];
        let pres: [u8; 7] = smp(c, handle, &preq).remove(0).try_into().unwrap();
        assert_eq!(
            pres,
            [0x02, 0x03, 0, 0x09, 16, 0, 0x01],
            "Just Works, bonding, its LTK to come"
        );
        let ia = reversed(c.address());
        let ra = reversed(heart_rate().address());
        let confirm =
            |r: &[u8; 16]| crypto::c1(&[0; 16], r, &preq, &pres, 0, &ia, RANDOM_ADDRESS, &ra);
        let mrand = [7u8; 16];
        let sconfirm = smp(c, handle, &[&[0x03][..], &confirm(&mrand)].concat()).remove(0);
        let srand: [u8; 16] = smp(c, handle, &[&[0x04][..], &mrand].concat()).remove(0)[1..]
            .try_into()
            .unwrap();
        assert_eq!(sconfirm[1..], confirm(&srand));
        let stk = crypto::s1(&[0; 16], &srand, &mrand);
        let events = enable_encryption(c, handle, 0, [0; 8], stk);
        assert_eq!(
            events,
            [vec![EV_ENCRYPTION_CHANGE, 4, SUCCESS, handle as u8, 0, 1]]
        );
        // The keys follow the event, at the next tick.
        assert!(c.take_acl().is_none());
        c.tick(0);
        let keys: Vec<Vec<u8>> = std::iter::from_fn(|| c.take_acl())
            .map(|p| p[8..].to_vec())
            .collect();
        assert_eq!((keys[0][0], keys[1][0]), (0x06, 0x07));
        (
            keys[0][1..].try_into().unwrap(),
            u16::from_le_bytes([keys[1][1], keys[1][2]]),
            keys[1][3..].try_into().unwrap(),
        )
    }

    #[test]
    fn a_host_pairs_encrypts_and_bonds() {
        let (mut c, handle) = connected();
        let (ltk, ediv, rand) = pair_legacy(&mut c, handle);
        let o = c.peripheral_observed("ble1").unwrap();
        assert_eq!(
            (
                o["encrypted"].clone(),
                o["key_size"].clone(),
                o["authenticated"].clone()
            ),
            (json!(true), json!(16), json!(false))
        );
        assert_eq!(
            (
                o["pairing"]["state"].clone(),
                o["pairing"]["bonded"].clone()
            ),
            (json!("paired"), json!(true))
        );
        assert_eq!(
            complete(&mut c, READ_ENCRYPTION_KEY_SIZE, &handle.to_le_bytes()),
            [SUCCESS, handle as u8, 0, 16]
        );
        // Encrypting again refreshes the key.
        complete(
            &mut c,
            SET_EVENT_MASK,
            &(DEFAULT_EVENT_MASK | 1 << 61 | 1 << 47).to_le_bytes(),
        );
        assert_eq!(
            enable_encryption(&mut c, handle, ediv, rand, ltk),
            [vec![EV_KEY_REFRESH_COMPLETE, 3, SUCCESS, handle as u8, 0]]
        );
        // On a new connection, the bond's key encrypts it.
        c.peripheral_command("ble1", &BleCommand::Disconnect)
            .unwrap();
        reports(&mut c);
        create_connection(&mut c, heart_rate().address());
        c.tick(ADVERTISING_INTERVAL_US);
        let handle = u16::from_le_bytes(reports(&mut c)[0][4..6].try_into().unwrap());
        assert_eq!(
            enable_encryption(&mut c, handle, ediv, rand, ltk),
            [vec![EV_ENCRYPTION_CHANGE, 4, SUCCESS, handle as u8, 0, 1]]
        );
        assert_eq!(c.peripheral_observed("ble1").unwrap()["encrypted"], true);
    }

    #[test]
    fn a_key_the_peripheral_lacks_or_does_not_match_fails() {
        let (mut c, handle) = connected();
        assert_eq!(
            enable_encryption(&mut c, handle, 1, [1; 8], [1; 16]),
            [vec![
                EV_ENCRYPTION_CHANGE,
                4,
                PIN_OR_KEY_MISSING,
                handle as u8,
                0,
                0
            ]]
        );
        let (_, ediv, rand) = pair_legacy(&mut c, handle);
        let events = enable_encryption(&mut c, handle, ediv, rand, [0; 16]);
        assert_eq!(
            events,
            [vec![
                EV_DISCONNECTION_COMPLETE,
                4,
                SUCCESS,
                handle as u8,
                0,
                MIC_FAILURE
            ]]
        );
        // Forgotten, the bond's key is one it lacks.
        c.peripheral_command("ble1", &BleCommand::Forget).unwrap();
        assert_eq!(
            c.peripheral_observed("ble1").unwrap()["pairing"]["bonded"],
            false
        );
    }

    #[test]
    fn the_peripheral_asks_the_host_to_pair() {
        let (mut c, handle) = connected();
        c.peripheral_command("ble1", &BleCommand::Pair).unwrap();
        let packet = c.take_acl().unwrap();
        assert_eq!(
            packet,
            acl(handle, PB_FIRST, &l2cap::frame(l2cap::SMP, &[0x0B, 0x09])),
            "Security Request: bonding, SC"
        );
    }

    #[test]
    fn le_encrypt_is_aes() {
        // Core 5.4 Vol 6 Part C §1.1's sample: the key and block, least significant octet first.
        let key: Vec<u8> = (0..16)
            .rev()
            .map(|i| {
                [
                    0x4C, 0x68, 0x38, 0x41, 0x39, 0xF5, 0x74, 0xD8, 0x36, 0xBC, 0xF3, 0x4E, 0x9D,
                    0xFB, 0x01, 0xBF,
                ][i]
            })
            .collect();
        let block: Vec<u8> = (0..16)
            .rev()
            .map(|i| {
                [
                    0x02, 0x13, 0x24, 0x35, 0x46, 0x57, 0x68, 0x79, 0xAC, 0xBD, 0xCE, 0xDF, 0xE0,
                    0xF1, 0x02, 0x13,
                ][i]
            })
            .collect();
        let r = complete(&mut controller(), LE_ENCRYPT, &[key, block].concat());
        let expected: Vec<u8> = [
            0x99, 0xAD, 0x1B, 0x52, 0x26, 0xA3, 0x7E, 0x3E, 0x05, 0x8E, 0x3B, 0x8E, 0x27, 0xC2,
            0xC6, 0x66,
        ]
        .into_iter()
        .rev()
        .collect();
        assert_eq!(r[1..], expected);
    }
}
