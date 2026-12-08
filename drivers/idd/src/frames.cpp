// Getting what Windows draws out of the driver: the frame section, and the thread that drains
// the swapchain into it. See section.h for the layout and why the driver creates the section.

#include "driver.h"
#include "trace.h"

#include <d3d11.h>
#include <dxgi1_4.h>
#include <new>
#include <sddl.h>
#include <stdio.h>
#include <string.h>
#include <wrl/client.h>

using Microsoft::WRL::ComPtr;

namespace agent_hardware {

// ---------------------------------------------------------------------------------------------
// The section.

NTSTATUS CreateFrameSection(DeviceContext* context) {
  UINT max_width = 0, max_height = 0;
  for (UINT i = 0; i < context->mode_count; ++i) {
    if (context->modes[i].hdisplay > max_width) max_width = context->modes[i].hdisplay;
    if (context->modes[i].vdisplay > max_height) max_height = context->modes[i].vdisplay;
  }
  const UINT64 slot_bytes = static_cast<UINT64>(max_width) * max_height * kBytesPerPixel;
  const UINT64 total = kHeaderBytes + slot_bytes * kSlotCount;

  // Protected, so nothing is inherited from the namespace's defaults; see section.h for who is
  // in it and why.
  wchar_t sddl[64 + kMaxSid];
  if (swprintf_s(sddl, L"D:P(A;;GA;;;SY)(A;;GA;;;LS)(A;;GR;;;%ls)", context->reader_sid) < 0) return STATUS_INVALID_PARAMETER;
  PSECURITY_DESCRIPTOR descriptor = nullptr;
  if (!ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl, SDDL_REVISION_1, &descriptor, nullptr)) {
    return Report("ConvertStringSecurityDescriptorToSecurityDescriptorW", HRESULT_FROM_WIN32(GetLastError()));
  }
  SECURITY_ATTRIBUTES security = {sizeof(security), descriptor, FALSE};
  // Backed by the paging file and committed up front (SEC_COMMIT): 66 MB at 4K for two slots,
  // touched only as frames are written.
  const HANDLE section = CreateFileMappingW(INVALID_HANDLE_VALUE, &security, PAGE_READWRITE | SEC_COMMIT,
                                            static_cast<DWORD>(total >> 32), static_cast<DWORD>(total), context->section_name);
  const DWORD error = GetLastError();
  LocalFree(descriptor);
  if (section == nullptr) return Report("CreateFileMappingW", HRESULT_FROM_WIN32(error));
  // Someone made this name first. Writing into it would be writing into their object, with their
  // DACL, so the monitor is refused instead.
  if (error == ERROR_ALREADY_EXISTS) {
    CloseHandle(section);
    Trace("CreateFrameSection: %ls already exists; refusing it", context->section_name);
    return STATUS_OBJECT_NAME_COLLISION;
  }
  void* view = MapViewOfFile(section, FILE_MAP_ALL_ACCESS, 0, 0, 0);
  if (view == nullptr) {
    const HRESULT failed = HRESULT_FROM_WIN32(GetLastError());
    CloseHandle(section);
    return Report("MapViewOfFile", failed);
  }

  // The memory starts zeroed; everything but the header's constants starts as zero means.
  auto* header = static_cast<SectionHeader*>(view);
  header->version = kSectionVersion;
  header->header_bytes = kHeaderBytes;
  header->slot_count = kSlotCount;
  header->slot_bytes = static_cast<UINT32>(slot_bytes);
  header->max_width = max_width;
  header->max_height = max_height;
  header->latest = static_cast<LONG>(kNoSlot);
  // The magic last, behind a barrier: a reader that sees it sees the rest.
  MemoryBarrier();
  header->magic = kSectionMagic;

  context->section = section;
  context->header = header;
  Trace("CreateFrameSection: %ls, %ux%u max, %llu bytes", context->section_name, max_width, max_height, total);
  return STATUS_SUCCESS;
}

void CloseFrameSection(DeviceContext* context) {
  if (context->header != nullptr) {
    // A reader still mapping it sees the monitor off and no mode, not a frozen picture.
    InterlockedExchange(&context->header->flags, 0);
    InterlockedExchange64(&context->header->mode, 0);
    UnmapViewOfFile(context->header);
    context->header = nullptr;
  }
  if (context->section != nullptr) {
    CloseHandle(context->section);
    context->section = nullptr;
  }
}

// ---------------------------------------------------------------------------------------------
// EDID -> modes, for EvtIddCxParseMonitorDescription. One host process may hold several of our
// devices (UMDF shares hosts by default), so this is a small table and not one global.

namespace {

struct Description {
  bool used;
  unsigned char edid[kEdidSize];
  WireTiming modes[kMaxModes];
  UINT mode_count;
};
constexpr UINT kMaxDescriptions = 32;
Description g_descriptions[kMaxDescriptions];
SRWLOCK g_descriptions_lock = SRWLOCK_INIT;

}  // namespace

void RegisterDescription(const DeviceContext* context) {
  AcquireSRWLockExclusive(&g_descriptions_lock);
  for (Description& d : g_descriptions) {
    if (d.used) continue;
    d.used = true;
    memcpy(d.edid, context->edid, kEdidSize);
    memcpy(d.modes, context->modes, sizeof(d.modes));
    d.mode_count = context->mode_count;
    break;
  }
  ReleaseSRWLockExclusive(&g_descriptions_lock);
}

void UnregisterDescription(const DeviceContext* context) {
  AcquireSRWLockExclusive(&g_descriptions_lock);
  for (Description& d : g_descriptions) {
    if (d.used && memcmp(d.edid, context->edid, kEdidSize) == 0) {
      d.used = false;
      break;
    }
  }
  ReleaseSRWLockExclusive(&g_descriptions_lock);
}

UINT FindDescriptionModes(const unsigned char* edid, WireTiming* out, UINT max) {
  UINT count = 0;
  AcquireSRWLockShared(&g_descriptions_lock);
  for (const Description& d : g_descriptions) {
    if (d.used && memcmp(d.edid, edid, kEdidSize) == 0) {
      count = d.mode_count < max ? d.mode_count : max;
      memcpy(out, d.modes, count * sizeof(WireTiming));
      break;
    }
  }
  ReleaseSRWLockShared(&g_descriptions_lock);
  return count;
}

// ---------------------------------------------------------------------------------------------
// The swapchain thread.

struct FrameProcessor {
  IDDCX_SWAPCHAIN swapchain;
  LUID render_adapter;
  HANDLE next_surface;
  HANDLE stop;
  HANDLE thread;
  SectionHeader* header;
};

namespace {

// The swapchain is only usable from a device on the adapter the OS chose to render on, so the
// device is made on that adapter, found by LUID, and not on the default one.
HRESULT OpenRenderDevice(LUID luid, ComPtr<ID3D11Device>* device, ComPtr<ID3D11DeviceContext>* immediate) {
  ComPtr<IDXGIFactory4> factory;
  HRESULT hr = CreateDXGIFactory2(0, IID_PPV_ARGS(&factory));
  if (FAILED(hr)) return hr;
  ComPtr<IDXGIAdapter1> adapter;
  hr = factory->EnumAdapterByLuid(luid, IID_PPV_ARGS(&adapter));
  if (FAILED(hr)) return hr;
  D3D_FEATURE_LEVEL level = {};
  return D3D11CreateDevice(adapter.Get(), D3D_DRIVER_TYPE_UNKNOWN, nullptr, D3D11_CREATE_DEVICE_BGRA_SUPPORT, nullptr, 0,
                           D3D11_SDK_VERSION, device->GetAddressOf(), &level, immediate->GetAddressOf());
}

void Fail(SectionHeader* header, const char* what, HRESULT hr) {
  Trace("  frames: %s -> 0x%08lx", what, static_cast<unsigned long>(hr));
  InterlockedExchange(&header->last_error, hr);
}

// What changed in this frame: the union of its dirty rects and the destinations of its moved
// regions (IDDCX_METADATA). Falls back to the whole surface when there are more than fit here or
// the OS will not say.
void ChangedRect(IDDCX_SWAPCHAIN swapchain, const IDDCX_METADATA& meta, UINT width, UINT height, UINT32 out[4]) {
  constexpr UINT kMaxRects = 64;
  RECT rects[kMaxRects];
  IDDCX_MOVEREGION moves[kMaxRects];
  LONG left = LONG_MAX, top = LONG_MAX, right = LONG_MIN, bottom = LONG_MIN;
  auto add = [&](const RECT& r) {
    if (r.left < left) left = r.left;
    if (r.top < top) top = r.top;
    if (r.right > right) right = r.right;
    if (r.bottom > bottom) bottom = r.bottom;
  };
  bool whole = meta.DirtyRectCount > kMaxRects || meta.MoveRegionCount > kMaxRects;
  if (!whole && meta.DirtyRectCount != 0) {
    IDARG_IN_GETDIRTYRECTS in = {meta.DirtyRectCount, rects};
    IDARG_OUT_GETDIRTYRECTS got = {};
    if (FAILED(IddCxSwapChainGetDirtyRects(swapchain, &in, &got))) whole = true;
    for (UINT i = 0; !whole && i < got.DirtyRectOutCount; ++i) add(rects[i]);
  }
  if (!whole && meta.MoveRegionCount != 0) {
    for (UINT i = 0; i < meta.MoveRegionCount; ++i) moves[i].Size = sizeof(IDDCX_MOVEREGION);
    IDARG_IN_GETMOVEREGIONS in = {meta.MoveRegionCount, moves};
    IDARG_OUT_GETMOVEREGIONS got = {};
    if (FAILED(IddCxSwapChainGetMoveRegions(swapchain, &in, &got))) whole = true;
    for (UINT i = 0; !whole && i < got.MoveRegionOutCount; ++i) add(moves[i].DestRect);
  }
  if (whole || right <= left || bottom <= top) {
    left = 0, top = 0, right = static_cast<LONG>(width), bottom = static_cast<LONG>(height);
  }
  if (left < 0) left = 0;
  if (top < 0) top = 0;
  if (right > static_cast<LONG>(width)) right = static_cast<LONG>(width);
  if (bottom > static_cast<LONG>(height)) bottom = static_cast<LONG>(height);
  out[0] = static_cast<UINT32>(left);
  out[1] = static_cast<UINT32>(top);
  out[2] = static_cast<UINT32>(right - left);
  out[3] = static_cast<UINT32>(bottom - top);
}

// Copies the mapped staging texture into the slot the reader is least likely to be in, under
// its seqlock, then publishes it as the latest.
void Publish(SectionHeader* header, const D3D11_MAPPED_SUBRESOURCE& mapped, const D3D11_TEXTURE2D_DESC& desc,
             const UINT32 rect[4]) {
  const LONG latest = InterlockedCompareExchange(&header->latest, 0, 0);
  const UINT slot = static_cast<UINT>(latest) == 0 ? 1 : 0;
  SlotHeader* s = &header->slots[slot];
  unsigned char* pixels = reinterpret_cast<unsigned char*>(header) + header->header_bytes +
                          static_cast<size_t>(slot) * header->slot_bytes;
  const UINT row = desc.Width * kBytesPerPixel;

  InterlockedIncrement64(&s->sequence);  // odd: being written
  for (UINT y = 0; y < desc.Height; ++y) {
    memcpy(pixels + static_cast<size_t>(y) * row, static_cast<const unsigned char*>(mapped.pData) + static_cast<size_t>(y) * mapped.RowPitch, row);
  }
  s->width = desc.Width;
  s->height = desc.Height;
  s->stride = row;
  s->format = static_cast<UINT32>(desc.Format);
  s->update = static_cast<UINT64>(InterlockedIncrement64(&header->updates));
  LARGE_INTEGER now = {};
  QueryPerformanceCounter(&now);
  s->qpc = now.QuadPart;
  memcpy(s->rect, rect, sizeof(s->rect));
  InterlockedIncrement64(&s->sequence);  // even: whole
  InterlockedExchange(&header->latest, static_cast<LONG>(slot));
}

DWORD WINAPI Run(LPVOID parameter) {
  auto* p = static_cast<FrameProcessor*>(parameter);
  SectionHeader* header = p->header;

  ComPtr<ID3D11Device> device;
  ComPtr<ID3D11DeviceContext> immediate;
  HRESULT hr = OpenRenderDevice(p->render_adapter, &device, &immediate);
  if (FAILED(hr)) {
    Fail(header, "no render device", hr);
    return 1;
  }
  ComPtr<IDXGIDevice> dxgi;
  hr = device.As(&dxgi);
  IDARG_IN_SWAPCHAINSETDEVICE set_device = {};
  set_device.pDevice = dxgi.Get();
  if (SUCCEEDED(hr)) hr = IddCxSwapChainSetDevice(p->swapchain, &set_device);
  if (FAILED(hr)) {
    Fail(header, "IddCxSwapChainSetDevice", hr);
    return 1;
  }

  ComPtr<ID3D11Texture2D> staging;
  D3D11_TEXTURE2D_DESC staged = {};
  HANDLE waits[2] = {p->stop, p->next_surface};
  for (;;) {
    IDARG_OUT_RELEASEANDACQUIREBUFFER buffer = {};
    hr = IddCxSwapChainReleaseAndAcquireBuffer(p->swapchain, &buffer);
    if (hr == E_PENDING) {
      // Nothing new presented. A timeout rather than INFINITE so a quiet swapchain still sees
      // the stop.
      if (WaitForMultipleObjects(2, waits, FALSE, 500) == WAIT_OBJECT_0) break;
      continue;
    }
    if (FAILED(hr)) {
      Trace("  frames: acquire -> 0x%08lx; the OS took the swapchain", static_cast<unsigned long>(hr));
      break;  // unassign is coming
    }
    InterlockedIncrement64(&header->frames);
    const IDDCX_METADATA& meta = buffer.MetaData;

    // No dirty rects and no moves: the OS is presenting the same frame again (IDDCX_METADATA),
    // which is no update to the picture, so it is neither copied nor counted.
    bool copied = false;
    D3D11_TEXTURE2D_DESC desc = {};
    UINT32 rect[4] = {};
    if ((meta.DirtyRectCount != 0 || meta.MoveRegionCount != 0) && !meta.HwProtectedSurface && meta.pSurface != nullptr) {
      ComPtr<ID3D11Texture2D> surface;
      hr = meta.pSurface->QueryInterface(IID_PPV_ARGS(&surface));
      if (SUCCEEDED(hr)) {
        surface->GetDesc(&desc);
        if (desc.Width > header->max_width || desc.Height > header->max_height) {
          Fail(header, "surface larger than the section", E_UNEXPECTED);
        } else {
          if (staging == nullptr || staged.Width != desc.Width || staged.Height != desc.Height || staged.Format != desc.Format) {
            staged = desc;
            staged.MipLevels = 1;
            staged.ArraySize = 1;
            staged.SampleDesc = DXGI_SAMPLE_DESC{1, 0};
            staged.Usage = D3D11_USAGE_STAGING;
            staged.BindFlags = 0;
            staged.CPUAccessFlags = D3D11_CPU_ACCESS_READ;
            staged.MiscFlags = 0;
            staging.Reset();
            hr = device->CreateTexture2D(&staged, nullptr, &staging);
            if (FAILED(hr)) {
              Fail(header, "CreateTexture2D (staging)", hr);
              staging.Reset();
            }
          }
          if (staging != nullptr) {
            immediate->CopyResource(staging.Get(), surface.Get());
            ChangedRect(p->swapchain, meta, desc.Width, desc.Height, rect);
            copied = true;
          }
        }
      } else {
        Fail(header, "surface is not a texture", hr);
      }
    }

    // The copy is submitted, which is what IddCx asks before the frame is handed back
    // (IddCxSwapChainFinishedProcessingFrame: "all GPU commands that use the surface"
    // submitted). Handing it back before waiting on the copy keeps the compositor unblocked.
    hr = IddCxSwapChainFinishedProcessingFrame(p->swapchain);
    if (FAILED(hr)) {
      Fail(header, "IddCxSwapChainFinishedProcessingFrame", hr);
      break;
    }

    if (copied) {
      D3D11_MAPPED_SUBRESOURCE mapped = {};
      hr = immediate->Map(staging.Get(), 0, D3D11_MAP_READ, 0, &mapped);  // waits for the copy
      if (SUCCEEDED(hr)) {
        Publish(header, mapped, desc, rect);
        immediate->Unmap(staging.Get(), 0);
      } else {
        Fail(header, "Map (staging)", hr);
      }
    }
    if (WaitForSingleObject(p->stop, 0) == WAIT_OBJECT_0) break;
  }
  Trace("  frames: thread ends after %lld frame(s), %lld update(s)", header->frames, header->updates);
  return 0;
}

}  // namespace

FrameProcessor* StartFrameProcessor(IDDCX_SWAPCHAIN swapchain, LUID render_adapter, HANDLE next_surface,
                                    SectionHeader* header) {
  if (header == nullptr) return nullptr;
  auto* p = new (std::nothrow) FrameProcessor{};
  if (p == nullptr) return nullptr;
  p->swapchain = swapchain;
  p->render_adapter = render_adapter;
  p->next_surface = next_surface;
  p->header = header;
  p->stop = CreateEventW(nullptr, TRUE, FALSE, nullptr);
  if (p->stop == nullptr) {
    delete p;
    return nullptr;
  }
  p->thread = CreateThread(nullptr, 0, Run, p, 0, nullptr);
  if (p->thread == nullptr) {
    CloseHandle(p->stop);
    delete p;
    return nullptr;
  }
  return p;
}

void StopFrameProcessor(FrameProcessor* p) {
  if (p == nullptr) return;
  SetEvent(p->stop);
  // Joined, not detached: the OS destroys the swapchain once unassign returns, and a thread
  // still holding a frame would be holding a freed object.
  WaitForSingleObject(p->thread, INFINITE);
  CloseHandle(p->thread);
  CloseHandle(p->stop);
  delete p;
}

}  // namespace agent_hardware
