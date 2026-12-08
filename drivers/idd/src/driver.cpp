// The IddCx callbacks: adapter and monitor life, and the mode lists. See driver.h for the shape.

// Once in the whole driver: this turns the DEVPROPKEYs declared in driver.h into definitions.
#include <initguid.h>

#include "driver.h"
#include "trace.h"

#include <d3dkmthk.h>  // reaches d3dkmdt.h, for the video signal standard the mode list reports
#include <sddl.h>
#include <string.h>

namespace agent_hardware {

// What one adapter can push, in bytes a second: its one monitor at 4K60, 32 bits a pixel.
// IddCx refuses a topology over this at mode-set rather than letting it stall later.
static constexpr UINT64 kMaxPipelineRate = 3840ULL * 2160 * 4 * 120;

// The largest mode the daemon offers (agent_hardware_core::DisplayMode::parse caps it at 4K)
// and the smallest any OS assumes (VGA). A property outside these is not one the daemon wrote.
static constexpr UINT kMaxWidth = 3840, kMaxHeight = 2160, kMinWidth = 640, kMinHeight = 480;

static const wchar_t kSectionPrefix[] = L"Global\\agent-hardware-idd-";

DISPLAYCONFIG_VIDEO_SIGNAL_INFO SignalInfo(const WireTiming& t, UINT divider) {
  const UINT32 pixel_rate = t.clock_khz * 1000;
  DISPLAYCONFIG_VIDEO_SIGNAL_INFO info = {};
  info.pixelRate = pixel_rate;
  info.hSyncFreq = DISPLAYCONFIG_RATIONAL{pixel_rate, t.htotal};
  info.vSyncFreq = DISPLAYCONFIG_RATIONAL{pixel_rate, static_cast<UINT32>(t.htotal) * t.vtotal};
  info.activeSize = DISPLAYCONFIG_2DREGION{t.hdisplay, t.vdisplay};
  info.totalSize = DISPLAYCONFIG_2DREGION{t.htotal, t.vtotal};
  info.AdditionalSignalInfo.videoStandard = D3DKMDT_VSS_OTHER;
  info.AdditionalSignalInfo.vSyncFreqDivider = divider;
  info.scanLineOrdering = DISPLAYCONFIG_SCANLINE_ORDERING_PROGRESSIVE;
  return info;
}

namespace {

// The adapter callbacks get only the adapter object, and have to find the device again.
struct AdapterContextData {
  DeviceContext* device;
};
WDF_DECLARE_CONTEXT_TYPE_WITH_NAME(AdapterContextData, GetAdapterContext)

bool ValidTiming(const WireTiming& t) {
  return t.clock_khz != 0 && t.hdisplay >= kMinWidth && t.hdisplay <= kMaxWidth && t.vdisplay >= kMinHeight &&
         t.vdisplay <= kMaxHeight && t.htotal > t.hdisplay && t.vtotal > t.vdisplay &&
         t.hsync_start >= t.hdisplay && t.hsync_end >= t.hsync_start && t.htotal >= t.hsync_end &&
         t.vsync_start >= t.vdisplay && t.vsync_end >= t.vsync_start && t.vtotal >= t.vsync_end;
}

// E-EDID 1.4 section 3.1 (the fixed header) and 3.11 (the checksum: all 128 bytes sum to 0).
bool ValidEdid(const unsigned char* edid) {
  static const unsigned char header[8] = {0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00};
  if (memcmp(edid, header, sizeof(header)) != 0) return false;
  unsigned char sum = 0;
  for (size_t i = 0; i < kEdidSize; ++i) sum = static_cast<unsigned char>(sum + edid[i]);
  return sum == 0;
}

// Reads one property into `out` (at most `capacity` bytes). Returns the size, or 0 if it is
// missing, of another type, or too big.
size_t ReadProperty(WDFDEVICE device, const DEVPROPKEY& key, DEVPROPTYPE want, void* out, size_t capacity) {
  WDF_DEVICE_PROPERTY_DATA data;
  WDF_DEVICE_PROPERTY_DATA_INIT(&data, &key);
  WDFMEMORY memory = nullptr;
  DEVPROPTYPE type = 0;
  const NTSTATUS status =
      WdfDeviceAllocAndQueryPropertyEx(device, &data, NonPagedPoolNx, WDF_NO_OBJECT_ATTRIBUTES, &memory, &type);
  if (!NT_SUCCESS(status) || memory == nullptr) {
    Trace("ReadProperty pid %lu: 0x%08lx", key.pid, static_cast<unsigned long>(status));
    return 0;
  }
  size_t size = 0;
  const void* buffer = WdfMemoryGetBuffer(memory, &size);
  size_t copied = 0;
  if (type == want && buffer != nullptr && size <= capacity) {
    memcpy(out, buffer, size);
    copied = size;
  } else {
    Trace("ReadProperty pid %lu: type %lu, %zu byte(s): refused", key.pid, type, size);
  }
  WdfObjectDelete(memory);
  return copied;
}

// A string property: terminated, and nothing else.
bool ReadString(WDFDEVICE device, const DEVPROPKEY& key, wchar_t* out, size_t capacity) {
  const size_t size = ReadProperty(device, key, DEVPROP_TYPE_STRING, out, capacity * sizeof(wchar_t));
  return size >= sizeof(wchar_t) && size % sizeof(wchar_t) == 0 && out[size / sizeof(wchar_t) - 1] == L'\0';
}

// The section name goes into the global object namespace, so it is held to exactly the shape
// the daemon makes: the prefix, then letters, digits and '-'.
bool ValidSectionName(const wchar_t* name) {
  const size_t prefix = wcslen(kSectionPrefix);
  if (wcsncmp(name, kSectionPrefix, prefix) != 0 || name[prefix] == L'\0') return false;
  for (const wchar_t* c = name + prefix; *c != L'\0'; ++c) {
    const bool ok = (*c >= L'a' && *c <= L'z') || (*c >= L'A' && *c <= L'Z') || (*c >= L'0' && *c <= L'9') || *c == L'-';
    if (!ok) return false;
  }
  return true;
}

// The reader SID ends up inside an SDDL string, so it is parsed and printed back in canonical
// form: whatever the property held, only a real SID reaches the DACL.
bool CanonicalSid(wchar_t* sid, size_t capacity) {
  PSID parsed = nullptr;
  if (!ConvertStringSidToSidW(sid, &parsed)) return false;
  wchar_t* text = nullptr;
  const bool ok = ConvertSidToStringSidW(parsed, &text) && wcslen(text) < capacity;
  if (ok) wcscpy_s(sid, capacity, text);
  if (text != nullptr) LocalFree(text);
  LocalFree(parsed);
  return ok;
}

// A device with a missing or malformed description gets no monitor: a monitor nobody asked for
// is worse than none, and the daemon sees the missing section and says so.
void ReadDescription(WDFDEVICE device, DeviceContext* context) {
  context->described = false;
  if (ReadProperty(device, DEVPKEY_AgentHardwareIdd_Edid, DEVPROP_TYPE_BINARY, context->edid, kEdidSize) != kEdidSize ||
      !ValidEdid(context->edid)) {
    Trace("ReadDescription: no valid EDID");
    return;
  }
  const size_t modes =
      ReadProperty(device, DEVPKEY_AgentHardwareIdd_Modes, DEVPROP_TYPE_BINARY, context->modes, sizeof(context->modes));
  if (modes == 0 || modes % sizeof(WireTiming) != 0) {
    Trace("ReadDescription: no valid mode list (%zu byte(s))", modes);
    return;
  }
  context->mode_count = static_cast<UINT>(modes / sizeof(WireTiming));
  for (UINT i = 0; i < context->mode_count; ++i) {
    if (!ValidTiming(context->modes[i])) {
      Trace("ReadDescription: mode %u is not a timing", i);
      return;
    }
  }
  if (!ReadString(device, DEVPKEY_AgentHardwareIdd_Section, context->section_name, kMaxName) ||
      !ValidSectionName(context->section_name)) {
    Trace("ReadDescription: no valid section name");
    return;
  }
  if (!ReadString(device, DEVPKEY_AgentHardwareIdd_Reader, context->reader_sid, kMaxSid) ||
      !CanonicalSid(context->reader_sid, kMaxSid)) {
    Trace("ReadDescription: no valid reader SID");
    return;
  }
  context->described = true;
  Trace("ReadDescription: %ux%u native, %u mode(s), section %ls, reader %ls", context->modes[0].hdisplay,
        context->modes[0].vdisplay, context->mode_count, context->section_name, context->reader_sid);
}

// The modes for an EDID handed back by the OS: the daemon's list if this is one of our monitors,
// else the EDID's own preferred detailed timing (E-EDID 1.4 section 3.10.2), so a description
// the registry does not know still yields a working mode rather than none.
UINT ModesForEdid(const unsigned char* edid, WireTiming* out, UINT max) {
  const UINT found = FindDescriptionModes(edid, out, max);
  if (found != 0 || max == 0) return found;
  const unsigned char* d = edid + 54;
  WireTiming t = {};
  t.clock_khz = (static_cast<UINT32>(d[0]) | (static_cast<UINT32>(d[1]) << 8)) * 10;
  t.hdisplay = static_cast<UINT16>(d[2] | ((d[4] >> 4) << 8));
  const UINT16 hblank = static_cast<UINT16>(d[3] | ((d[4] & 0x0F) << 8));
  t.vdisplay = static_cast<UINT16>(d[5] | ((d[7] >> 4) << 8));
  const UINT16 vblank = static_cast<UINT16>(d[6] | ((d[7] & 0x0F) << 8));
  const UINT16 hfront = static_cast<UINT16>(d[8] | (((d[11] >> 6) & 3) << 8));
  const UINT16 hsync = static_cast<UINT16>(d[9] | (((d[11] >> 4) & 3) << 8));
  const UINT16 vfront = static_cast<UINT16>((d[10] >> 4) | (((d[11] >> 2) & 3) << 4));
  const UINT16 vsync = static_cast<UINT16>((d[10] & 0x0F) | ((d[11] & 3) << 4));
  t.hsync_start = t.hdisplay + hfront;
  t.hsync_end = t.hsync_start + hsync;
  t.htotal = t.hdisplay + hblank;
  t.vsync_start = t.vdisplay + vfront;
  t.vsync_end = t.vsync_start + vsync;
  t.vtotal = t.vdisplay + vblank;
  if (!ValidTiming(t)) return 0;
  out[0] = t;
  return 1;
}

_Use_decl_annotations_
NTSTATUS EvtParseMonitorDescription(const IDARG_IN_PARSEMONITORDESCRIPTION* in, IDARG_OUT_PARSEMONITORDESCRIPTION* out) {
  if (in->MonitorDescription.Type != IDDCX_MONITOR_DESCRIPTION_TYPE_EDID || in->MonitorDescription.DataSize != kEdidSize) {
    return STATUS_INVALID_PARAMETER;
  }
  WireTiming modes[kMaxModes];
  const UINT count = ModesForEdid(static_cast<const unsigned char*>(in->MonitorDescription.pData), modes, kMaxModes);
  if (count == 0) return STATUS_INVALID_PARAMETER;
  Trace("EvtParseMonitorDescription: %u mode(s), buffer %u", count, in->MonitorModeBufferInputCount);
  out->MonitorModeBufferOutputCount = count;
  out->PreferredMonitorModeIdx = 0;  // the native mode is first
  // A zero-length buffer is the OS asking how many there are.
  if (in->MonitorModeBufferInputCount == 0) return STATUS_SUCCESS;
  if (in->MonitorModeBufferInputCount < count) return STATUS_BUFFER_TOO_SMALL;
  for (UINT i = 0; i < count; ++i) {
    in->pMonitorModes[i].Size = sizeof(IDDCX_MONITOR_MODE);
    in->pMonitorModes[i].Origin = IDDCX_MONITOR_MODE_ORIGIN_MONITORDESCRIPTOR;
    in->pMonitorModes[i].MonitorVideoSignalInfo = SignalInfo(modes[i], 0);
  }
  return STATUS_SUCCESS;
}

_Use_decl_annotations_
NTSTATUS EvtMonitorGetDefaultModes(IDDCX_MONITOR monitor, const IDARG_IN_GETDEFAULTDESCRIPTIONMODES* in,
                                   IDARG_OUT_GETDEFAULTDESCRIPTIONMODES* out) {
  // Only reached for a monitor created without a description, which this driver never makes;
  // answering with the native mode keeps even that case a working display.
  const DeviceContext* device = GetMonitorContext(monitor)->device;
  out->DefaultMonitorModeBufferOutputCount = 1;
  out->PreferredMonitorModeIdx = 0;
  if (in->DefaultMonitorModeBufferInputCount == 0) return STATUS_SUCCESS;
  in->pDefaultMonitorModes[0].Size = sizeof(IDDCX_MONITOR_MODE);
  in->pDefaultMonitorModes[0].Origin = IDDCX_MONITOR_MODE_ORIGIN_DRIVER;
  in->pDefaultMonitorModes[0].MonitorVideoSignalInfo = SignalInfo(device->modes[0], 0);
  return STATUS_SUCCESS;
}

_Use_decl_annotations_
NTSTATUS EvtMonitorQueryTargetModes(IDDCX_MONITOR monitor, const IDARG_IN_QUERYTARGETMODES* in,
                                    IDARG_OUT_QUERYTARGETMODES* out) {
  const DeviceContext* device = GetMonitorContext(monitor)->device;
  const UINT count = device->mode_count;
  out->TargetModeBufferOutputCount = count;
  if (in->TargetModeBufferInputCount == 0) return STATUS_SUCCESS;
  if (in->TargetModeBufferInputCount < count) return STATUS_BUFFER_TOO_SMALL;
  // The target modes are the monitor modes: there is no scaler between them, so a target mode
  // the monitor does not list would be a mode nothing can show.
  for (UINT i = 0; i < count; ++i) {
    const WireTiming& t = device->modes[i];
    in->pTargetModes[i].Size = sizeof(IDDCX_TARGET_MODE);
    // One desktop frame per wire frame.
    in->pTargetModes[i].TargetVideoSignalInfo.targetVideoSignalInfo = SignalInfo(t, 1);
    // 32 bits a pixel at the mode's refresh, the unit kMaxPipelineRate is in.
    const UINT64 refresh = (static_cast<UINT64>(t.clock_khz) * 1000 + static_cast<UINT64>(t.htotal) * t.vtotal - 1) /
                           (static_cast<UINT64>(t.htotal) * t.vtotal);
    in->pTargetModes[i].RequiredBandwidth = static_cast<UINT64>(t.hdisplay) * t.vdisplay * 4 * refresh;
  }
  return STATUS_SUCCESS;
}

// The mode the OS drives is what `get` reports and what a picture's size must match, so it is
// published from here, the one place the OS says which mode it set (or that the path is off).
_Use_decl_annotations_
NTSTATUS EvtAdapterCommitModes(IDDCX_ADAPTER adapter, const IDARG_IN_COMMITMODES* in) {
  DeviceContext* device = GetAdapterContext(adapter)->device;
  if (device == nullptr || device->header == nullptr) return STATUS_SUCCESS;
  SectionHeader* header = device->header;
  bool active = false;
  for (UINT i = 0; i < in->PathCount; ++i) {
    const IDDCX_PATH& path = in->pPaths[i];
    if (path.MonitorObject != device->monitor || (path.Flags & IDDCX_PATH_FLAGS_ACTIVE) == 0) continue;
    const DISPLAYCONFIG_VIDEO_SIGNAL_INFO& s = path.TargetVideoSignalInfo;
    active = true;
    InterlockedExchange64(&header->mode, static_cast<LONG64>(s.activeSize.cx) | (static_cast<LONG64>(s.activeSize.cy) << 32));
    InterlockedExchange64(&header->refresh,
                          static_cast<LONG64>(s.vSyncFreq.Numerator) | (static_cast<LONG64>(s.vSyncFreq.Denominator) << 32));
    InterlockedExchange64(&header->updates_at_modeset, InterlockedCompareExchange64(&header->updates, 0, 0));
    InterlockedIncrement64(&header->modesets);
    InterlockedOr(&header->flags, kFlagActive);
    Trace("EvtAdapterCommitModes: %ux%u, %u/%u Hz", s.activeSize.cx, s.activeSize.cy, s.vSyncFreq.Numerator,
          s.vSyncFreq.Denominator);
  }
  if (!active) {
    InterlockedAnd(&header->flags, ~kFlagActive);
    InterlockedExchange64(&header->mode, 0);
    Trace("EvtAdapterCommitModes: %u path(s), none active for our monitor", in->PathCount);
  }
  return STATUS_SUCCESS;
}

// No hardware cursor is set up, on purpose: the pointer is then drawn into the desktop image,
// so a screenshot shows it where a person looking at the monitor would see it. The cost,
// measured with an IddCx test driver: a software pointer on one display makes the pointer lag a
// little on every display while it exists.
_Use_decl_annotations_
NTSTATUS EvtMonitorAssignSwapChain(IDDCX_MONITOR monitor, const IDARG_IN_SETSWAPCHAIN* in) {
  DeviceContext* device = GetMonitorContext(monitor)->device;
  Trace("EvtMonitorAssignSwapChain: render adapter %08lx:%08lx", in->RenderAdapterLuid.HighPart,
        in->RenderAdapterLuid.LowPart);
  StopFrameProcessor(device->processor);
  device->processor = StartFrameProcessor(in->hSwapChain, in->RenderAdapterLuid, in->hNextSurfaceAvailable, device->header);
  if (device->processor == nullptr) return STATUS_UNSUCCESSFUL;
  InterlockedOr(&device->header->flags, kFlagOn);
  return STATUS_SUCCESS;
}

_Use_decl_annotations_
NTSTATUS EvtMonitorUnassignSwapChain(IDDCX_MONITOR monitor) {
  DeviceContext* device = GetMonitorContext(monitor)->device;
  Trace("EvtMonitorUnassignSwapChain");
  StopFrameProcessor(device->processor);
  device->processor = nullptr;
  InterlockedAnd(&device->header->flags, ~kFlagOn);
  return STATUS_SUCCESS;
}

NTSTATUS CreateMonitor(DeviceContext* device) {
  WDF_OBJECT_ATTRIBUTES attributes;
  WDF_OBJECT_ATTRIBUTES_INIT_CONTEXT_TYPE(&attributes, MonitorContextData);

  IDDCX_MONITOR_INFO info = {};
  info.Size = sizeof(info);
  // HDMI, as the EDID's video input definition says (gud.rs `edid`, byte 20).
  info.MonitorType = DISPLAYCONFIG_OUTPUT_TECHNOLOGY_HDMI;
  info.ConnectorIndex = 0;
  info.MonitorDescription.Size = sizeof(info.MonitorDescription);
  info.MonitorDescription.Type = IDDCX_MONITOR_DESCRIPTION_TYPE_EDID;
  info.MonitorDescription.DataSize = kEdidSize;
  info.MonitorDescription.pData = device->edid;
  // A container id groups a monitor's device nodes. Derived from the EDID's serial number
  // (bytes 12-15), so the same display plugged again is the same container, not a new one.
  info.MonitorContainerId = GUID{0x1e6b54c3, 0x8a0d, 0x4f29, {0x9b, 0x7e, 0, 0, 0, 0, 0, 0}};
  for (int i = 0; i < 4; ++i) info.MonitorContainerId.Data4[4 + i] = device->edid[12 + i];

  IDARG_IN_MONITORCREATE create = {};
  create.ObjectAttributes = &attributes;
  create.pMonitorInfo = &info;
  IDARG_OUT_MONITORCREATE created = {};
  NTSTATUS status = Report("IddCxMonitorCreate", IddCxMonitorCreate(device->adapter, &create, &created));
  if (!NT_SUCCESS(status)) return status;
  GetMonitorContext(created.MonitorObject)->device = device;
  device->monitor = created.MonitorObject;

  IDARG_OUT_MONITORARRIVAL arrival = {};
  status = Report("IddCxMonitorArrival", IddCxMonitorArrival(created.MonitorObject, &arrival));
  if (NT_SUCCESS(status)) {
    // Published so the daemon can find this monitor in QueryDisplayConfig: target ids restart
    // per adapter, so only the pair names one display.
    InterlockedExchange64(&device->header->adapter_luid, static_cast<LONG64>(arrival.OsAdapterLuid.LowPart) |
                                                             (static_cast<LONG64>(arrival.OsAdapterLuid.HighPart) << 32));
    InterlockedExchange(&device->header->target_id, static_cast<LONG>(arrival.OsTargetId));
    Trace("  arrived on adapter %08lx:%08lx target %u", arrival.OsAdapterLuid.HighPart, arrival.OsAdapterLuid.LowPart,
          arrival.OsTargetId);
  }
  return status;
}

_Use_decl_annotations_
NTSTATUS EvtAdapterInitFinished(IDDCX_ADAPTER adapter, const IDARG_IN_ADAPTER_INIT_FINISHED* in) {
  // The OS reports a failed init here rather than failing the call that started it.
  Trace("EvtAdapterInitFinished: 0x%08lx", static_cast<unsigned long>(in->AdapterInitStatus));
  if (!NT_SUCCESS(in->AdapterInitStatus)) return STATUS_SUCCESS;
  DeviceContext* device = GetAdapterContext(adapter)->device;
  if (device == nullptr || !device->described) return STATUS_SUCCESS;
  device->adapter = adapter;

  // The section first: the monitor's arrival starts mode commits and frames, which write to it.
  NTSTATUS status = CreateFrameSection(device);
  if (!NT_SUCCESS(status)) return status;
  RegisterDescription(device);
  return CreateMonitor(device);
}

_Use_decl_annotations_
NTSTATUS EvtDeviceD0Entry(WDFDEVICE wdf_device, WDF_POWER_DEVICE_STATE previous) {
  UNREFERENCED_PARAMETER(previous);
  DeviceContext* device = GetDeviceContext(wdf_device);
  // A resume comes back through here; the adapter and its monitor are already up.
  if (device->adapter != nullptr) return STATUS_SUCCESS;

  IDDCX_ENDPOINT_VERSION version = {};
  version.Size = sizeof(version);
  version.MajorVer = 1;

  IDDCX_ADAPTER_CAPS caps = {};
  caps.Size = sizeof(caps);
  caps.Flags = IDDCX_ADAPTER_FLAGS_NONE;
  caps.MaxMonitorsSupported = 1;
  caps.MaxDisplayPipelineRate = kMaxPipelineRate;
  caps.EndPointDiagnostics.Size = sizeof(caps.EndPointDiagnostics);
  caps.EndPointDiagnostics.GammaSupport = IDDCX_FEATURE_IMPLEMENTATION_NONE;
  caps.EndPointDiagnostics.TransmissionType = IDDCX_TRANSMISSION_TYPE_WIRED_OTHER;
  caps.EndPointDiagnostics.pEndPointFriendlyName = L"agent-hardware display";
  caps.EndPointDiagnostics.pEndPointManufacturerName = L"agent-hardware";
  caps.EndPointDiagnostics.pEndPointModelName = L"agent-hardware IddCx display";
  caps.EndPointDiagnostics.pFirmwareVersion = &version;
  caps.EndPointDiagnostics.pHardwareVersion = &version;

  WDF_OBJECT_ATTRIBUTES attributes;
  WDF_OBJECT_ATTRIBUTES_INIT_CONTEXT_TYPE(&attributes, AdapterContextData);
  IDARG_IN_ADAPTER_INIT init = {};
  init.WdfDevice = wdf_device;
  init.pCaps = &caps;
  init.ObjectAttributes = &attributes;
  IDARG_OUT_ADAPTER_INIT started = {};
  const NTSTATUS status = Report("IddCxAdapterInitAsync", IddCxAdapterInitAsync(&init, &started));
  if (!NT_SUCCESS(status)) return status;
  // EvtAdapterInitFinished needs its way back to the device. It can in principle run before
  // this store; it then finds no device and makes no monitor, which the daemon reports as a
  // missing section instead of the driver dereferencing nothing.
  GetAdapterContext(started.AdapterObject)->device = device;
  return STATUS_SUCCESS;
}

// The device is going (the daemon closed its handle): the swapchain thread, the registry entry
// and the section go with it. IddCx unassigns the swapchain first, so the processor is normally
// gone already.
_Use_decl_annotations_
void EvtDeviceCleanup(WDFOBJECT object) {
  DeviceContext* device = GetDeviceContext(static_cast<WDFDEVICE>(object));
  Trace("EvtDeviceCleanup");
  StopFrameProcessor(device->processor);
  device->processor = nullptr;
  UnregisterDescription(device);
  CloseFrameSection(device);
}

_Use_decl_annotations_
NTSTATUS EvtDeviceAdd(WDFDRIVER driver, PWDFDEVICE_INIT device_init) {
  UNREFERENCED_PARAMETER(driver);

  IDD_CX_CLIENT_CONFIG config;
  IDD_CX_CLIENT_CONFIG_INIT(&config);
  config.EvtIddCxParseMonitorDescription = EvtParseMonitorDescription;
  config.EvtIddCxAdapterInitFinished = EvtAdapterInitFinished;
  config.EvtIddCxAdapterCommitModes = EvtAdapterCommitModes;
  config.EvtIddCxMonitorGetDefaultDescriptionModes = EvtMonitorGetDefaultModes;
  config.EvtIddCxMonitorQueryTargetModes = EvtMonitorQueryTargetModes;
  config.EvtIddCxMonitorAssignSwapChain = EvtMonitorAssignSwapChain;
  config.EvtIddCxMonitorUnassignSwapChain = EvtMonitorUnassignSwapChain;
  // No EvtIddCxDeviceIoControl: the driver takes no requests. What it shows is fixed when the
  // device is created.

  Trace("EvtDeviceAdd");
  NTSTATUS status = Report("IddCxDeviceInitConfig", IddCxDeviceInitConfig(device_init, &config));
  if (!NT_SUCCESS(status)) return status;

  WDF_PNPPOWER_EVENT_CALLBACKS power;
  WDF_PNPPOWER_EVENT_CALLBACKS_INIT(&power);
  power.EvtDeviceD0Entry = EvtDeviceD0Entry;
  WdfDeviceInitSetPnpPowerEventCallbacks(device_init, &power);

  WDF_OBJECT_ATTRIBUTES attributes;
  WDF_OBJECT_ATTRIBUTES_INIT_CONTEXT_TYPE(&attributes, DeviceContext);
  attributes.EvtCleanupCallback = EvtDeviceCleanup;
  WDFDEVICE device = nullptr;
  status = Report("WdfDeviceCreate", WdfDeviceCreate(&device_init, &attributes, &device));
  if (!NT_SUCCESS(status)) return status;

  status = Report("IddCxDeviceInitialize", IddCxDeviceInitialize(device));
  if (!NT_SUCCESS(status)) return status;

  // The framework zeroes the context; only the description needs filling in.
  ReadDescription(device, GetDeviceContext(device));
  return STATUS_SUCCESS;
}

}  // namespace
}  // namespace agent_hardware

extern "C" NTSTATUS DriverEntry(PDRIVER_OBJECT driver_object, PUNICODE_STRING registry_path) {
  WDF_DRIVER_CONFIG config;
  WDF_DRIVER_CONFIG_INIT(&config, agent_hardware::EvtDeviceAdd);
  config.DriverPoolTag = 'dIhA';
  agent_hardware::Trace("DriverEntry");
  return WdfDriverCreate(driver_object, registry_path, WDF_NO_OBJECT_ATTRIBUTES, &config, WDF_NO_HANDLE);
}
