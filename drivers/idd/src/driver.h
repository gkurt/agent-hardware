// agent-hardware's Indirect Display (IddCx) driver: one software device is one adapter with one
// monitor on it, described entirely by the device properties the daemon set when it created the
// device (SwDeviceCreate). Creating the device is plugging the monitor in; closing the daemon's
// handle (unplug, or the daemon exiting) removes it. The driver takes no IOCTLs: whoever can ask
// it for a display could already create devices, which is an administrator.
//
// What Windows draws on the monitor is copied, frame by frame, into a named section the daemon
// maps (see section.h for its layout and security).

#pragma once

// A user-mode driver still speaks NTSTATUS; this puts those values in reach of a user-mode
// translation unit. Both lines have to come before <windows.h>.
#define UMDF_USING_NTSTATUS
#include <ntstatus.h>

#include <windows.h>
#include <wdf.h>
#include <iddcx.h>

#include "section.h"

namespace agent_hardware {

constexpr size_t kEdidSize = 128;
// The most modes one monitor offers: the native one and the standard smaller sizes the daemon
// lists (crates/agent-hardware-usb/src/gud.rs `modes`, ten at most).
constexpr UINT kMaxModes = 16;
// Section names are `Global\agent-hardware-idd-<serial>-<nonce>`; this bounds them.
constexpr size_t kMaxName = 128;
constexpr size_t kMaxSid = 192;

// One video timing as the daemon sends it: gud_display_mode_req's 24 bytes (include/drm/gud.h),
// little-endian: pixel clock in kHz, then horizontal and vertical active, sync start, sync end
// and total, then flags.
#pragma pack(push, 1)
struct WireTiming {
  UINT32 clock_khz;
  UINT16 hdisplay, hsync_start, hsync_end, htotal;
  UINT16 vdisplay, vsync_start, vsync_end, vtotal;
  UINT32 flags;
};
#pragma pack(pop)
static_assert(sizeof(WireTiming) == 24, "gud_display_mode_req is 24 bytes");

// The device properties the daemon writes, in its own property set. Custom: there is no
// standard key for "what monitor should this software device host". Keep in step with
// crates/agent-hardware-windows/src/idd.rs.
// {6f1c2a9e-3b7d-4e58-a2c4-9d0e7b51f3a6}

// DEVPROP_TYPE_BINARY: the monitor's EDID, one 128-byte E-EDID 1.4 block.
DEFINE_DEVPROPKEY(DEVPKEY_AgentHardwareIdd_Edid, 0x6f1c2a9e, 0x3b7d, 0x4e58, 0xa2, 0xc4, 0x9d, 0x0e, 0x7b, 0x51, 0xf3, 0xa6,
                  2);
// DEVPROP_TYPE_BINARY: the modes, WireTiming records, the preferred (native) one first.
DEFINE_DEVPROPKEY(DEVPKEY_AgentHardwareIdd_Modes, 0x6f1c2a9e, 0x3b7d, 0x4e58, 0xa2, 0xc4, 0x9d, 0x0e, 0x7b, 0x51, 0xf3, 0xa6,
                  3);
// DEVPROP_TYPE_STRING: the frame section's name, `Global\agent-hardware-idd-...`.
DEFINE_DEVPROPKEY(DEVPKEY_AgentHardwareIdd_Section, 0x6f1c2a9e, 0x3b7d, 0x4e58, 0xa2, 0xc4, 0x9d, 0x0e, 0x7b, 0x51, 0xf3, 0xa6,
                  4);
// DEVPROP_TYPE_STRING: the SID, as `S-1-5-...`, of the user the daemon runs as: the reader the
// section's DACL lets in.
DEFINE_DEVPROPKEY(DEVPKEY_AgentHardwareIdd_Reader, 0x6f1c2a9e, 0x3b7d, 0x4e58, 0xa2, 0xc4, 0x9d, 0x0e, 0x7b, 0x51, 0xf3, 0xa6,
                  5);

struct FrameProcessor;

// What the daemon asked for, and the section. The device owns the EDID bytes because IddCx is
// not documented to copy a monitor description, and the device outlives its monitor.
struct DeviceContext {
  bool described;  // every property read and valid
  unsigned char edid[kEdidSize];
  WireTiming modes[kMaxModes];
  UINT mode_count;
  wchar_t section_name[kMaxName];
  wchar_t reader_sid[kMaxSid];

  IDDCX_ADAPTER adapter;
  IDDCX_MONITOR monitor;
  HANDLE section;
  SectionHeader* header;  // the mapped view; the pixels follow at header_bytes
  FrameProcessor* processor;
};
WDF_DECLARE_CONTEXT_TYPE_WITH_NAME(DeviceContext, GetDeviceContext)

struct MonitorContextData {
  DeviceContext* device;
};
WDF_DECLARE_CONTEXT_TYPE_WITH_NAME(MonitorContextData, GetMonitorContext)

// The signal description of one mode. `divider` is 0 for IDDCX_MONITOR_MODE, which requires it
// to be, and 1 for IDDCX_TARGET_MODE, which requires it not to be: the same struct, opposite
// rules, and getting it wrong fails IddCxMonitorArrival with STATUS_INVALID_PARAMETER several
// callbacks later.
DISPLAYCONFIG_VIDEO_SIGNAL_INFO SignalInfo(const WireTiming& t, UINT divider);

// Creates the section for the largest of `context`'s modes, with the DACL section.h describes.
NTSTATUS CreateFrameSection(DeviceContext* context);
void CloseFrameSection(DeviceContext* context);

// Starts the thread that drains the swapchain into the section, and stops it. A frame acquired
// and never released stalls the whole desktop compositor, not just this display.
FrameProcessor* StartFrameProcessor(IDDCX_SWAPCHAIN swapchain, LUID render_adapter, HANDLE next_surface,
                                    SectionHeader* header);
void StopFrameProcessor(FrameProcessor* processor);

// Remembers which modes go with which EDID, for EvtIddCxParseMonitorDescription: that callback
// is handed the EDID alone, with no device or monitor to find the daemon's mode list on.
void RegisterDescription(const DeviceContext* context);
void UnregisterDescription(const DeviceContext* context);
UINT FindDescriptionModes(const unsigned char* edid, WireTiming* out, UINT max);

}  // namespace agent_hardware
