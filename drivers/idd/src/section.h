// The frame section: how the driver hands the daemon what Windows draws on the monitor.
//
// This layout is a contract with crates/agent-hardware-windows/src/idd/section.rs, which reads
// it. Change one and change the other, and bump kSectionVersion.
//
// Who creates it, and why. The driver runs in WUDFHost.exe, a LocalService process in session 0;
// the daemon runs in the user's session. The driver creates the section, because:
//
//   - Only the driver knows when the monitor exists and what the largest mode is, so creating it
//     in EvtAdapterInitFinished ties the section's life to the monitor's and nothing else.
//   - A session 0 process names `Global\` objects natively. A process in an interactive session
//     needs SeCreateGlobalPrivilege for that, which the elevated daemon has but a squatter
//     without admin rights does not: so nobody below an administrator can pre-create the name
//     and feed the daemon pictures. The driver refuses a name that already exists rather than
//     write into a section someone else made.
//   - The creator gets the access it asked for whatever the new DACL says, so the driver does
//     not depend on how restricted its host token is (UMDF host tokens have changed across
//     Windows releases; an object the daemon created would have to grant whatever that token
//     is, which is not documented).
//
// Its DACL, protected (no inheritance), is:
//
//   SYSTEM, LOCAL SERVICE   all access   (the host runs as one of them)
//   the reader's SID        read         (the user the daemon runs as, from the device property)
//
// The reader SID is the daemon's token user, which is the same SID elevated or not, so the
// section is readable by the user who plugged the display and by no other non-admin user. The
// object carries no mandatory label, so it is medium integrity: the daemon reads it at medium or
// high integrity without a no-read-up rule in the way.
//
// Layout. A 4 KiB header, then kSlotCount pixel slots each `slot_bytes` long (the largest mode,
// 4 bytes a pixel). Two slots so the driver never writes the slot the daemon is most likely
// copying: it alternates, and a reader is only torn if the driver writes twice during one copy,
// which the per-slot sequence (a seqlock: odd while writing) detects anyway. Pixels are rows of
// `width` BGRA pixels (DXGI_FORMAT_B8G8R8A8_UNORM, the format IddCx surfaces always have per
// IDDCX_METADATA.pSurface), tightly packed: stride is width * 4.
//
// There is no event: the daemon pulls (Monitor::picture() on a screenshot, and on its own frame
// clock while recording), so a counter it reads when it wants a picture is all it needs.

#pragma once

#include <windows.h>

namespace agent_hardware {

constexpr UINT32 kSectionMagic = 0x44494841;  // "AHID", little-endian
constexpr UINT32 kSectionVersion = 1;
constexpr UINT32 kHeaderBytes = 4096;
constexpr UINT32 kSlotCount = 2;
constexpr UINT32 kNoSlot = 0xFFFFFFFFu;
constexpr UINT32 kBytesPerPixel = 4;

// `flags` bits.
// The OS committed a mode for this monitor's path (EvtIddCxAdapterCommitModes, path active).
constexpr LONG kFlagActive = 1;
// The OS assigned a swapchain, so it composes the desktop for this monitor: the monitor is on.
// IddCx takes the swapchain away when the display is turned off or leaves the topology.
constexpr LONG kFlagOn = 2;

// One pixel slot's description. 64 bytes.
struct SlotHeader {
  volatile LONG64 sequence;  // odd while the driver writes this slot
  UINT32 width;
  UINT32 height;
  UINT32 stride;  // bytes a row: width * 4
  UINT32 format;  // DXGI_FORMAT of the surface the pixels came from
  UINT64 update;  // the header's `updates` count this frame was
  INT64 qpc;      // QueryPerformanceCounter when it was copied (system-wide on Windows 10+)
  UINT32 rect[4];  // what changed: x, y, width, height (union of dirty and moved rects)
  UINT64 reserved;
};
static_assert(sizeof(SlotHeader) == 64, "slot header is 64 bytes");

struct SectionHeader {
  UINT32 magic;         // 0
  UINT32 version;       // 4
  UINT32 header_bytes;  // 8: where slot 0's pixels start
  UINT32 slot_count;    // 12
  UINT32 slot_bytes;    // 16: max_width * max_height * 4
  UINT32 max_width;     // 20
  UINT32 max_height;    // 24
  volatile LONG flags;  // 28: kFlag*
  // The mode the OS drives: width | height << 32, zero while no path is active.
  volatile LONG64 mode;  // 32
  // Its refresh as a rational: numerator | denominator << 32.
  volatile LONG64 refresh;  // 40
  volatile LONG64 modesets;  // 48: modes committed
  volatile LONG64 frames;    // 56: frames the OS presented, repeats included
  volatile LONG64 updates;   // 64: frames that changed something
  volatile LONG64 updates_at_modeset;  // 72: `updates` when the mode was last set
  volatile LONG latest;      // 80: the slot last completed, or kNoSlot
  volatile LONG last_error;  // 84: the last failure, an HRESULT or NTSTATUS; 0 if none
  volatile LONG64 adapter_luid;  // 88: the OS adapter LUID: LowPart | HighPart << 32
  volatile LONG target_id;       // 96: the OS target id of the monitor
  UINT32 reserved0;              // 100
  UINT64 reserved1[3];           // 104..128
  SlotHeader slots[kSlotCount];  // 128..256
};
static_assert(offsetof(SectionHeader, flags) == 28, "layout");
static_assert(offsetof(SectionHeader, mode) == 32, "layout");
static_assert(offsetof(SectionHeader, updates_at_modeset) == 72, "layout");
static_assert(offsetof(SectionHeader, latest) == 80, "layout");
static_assert(offsetof(SectionHeader, adapter_luid) == 88, "layout");
static_assert(offsetof(SectionHeader, target_id) == 96, "layout");
static_assert(offsetof(SectionHeader, slots) == 128, "layout");
static_assert(sizeof(SectionHeader) == 256, "layout");
static_assert(sizeof(SectionHeader) <= kHeaderBytes, "the header fits its page");

}  // namespace agent_hardware
