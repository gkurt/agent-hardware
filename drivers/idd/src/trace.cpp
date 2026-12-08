#include "trace.h"

#include <windows.h>

#include <stdarg.h>
#include <stdio.h>
#include <string.h>

namespace agent_hardware {
namespace {

// ProgramData, because the host's service account has no profile worth writing into, and
// LOCAL SERVICE may create files there (Users have create-file on its root).
const char kPath[] = R"(C:\ProgramData\agent-hardware-idd.log)";

}  // namespace

void Trace(const char* format, ...) {
  char line[512];
  SYSTEMTIME now = {};
  GetLocalTime(&now);
  const int stamped = _snprintf_s(line, sizeof(line), _TRUNCATE, "%02u:%02u:%02u.%03u  %5lu  ", now.wHour,
                                  now.wMinute, now.wSecond, now.wMilliseconds, GetCurrentThreadId());
  if (stamped < 0) return;

  va_list arguments;
  va_start(arguments, format);
  const int written = _vsnprintf_s(line + stamped, sizeof(line) - stamped, _TRUNCATE, format, arguments);
  va_end(arguments);
  if (written < 0) return;

  const size_t length = strlen(line);
  if (length + 2 < sizeof(line)) {
    line[length] = '\r';
    line[length + 1] = '\n';
    line[length + 2] = '\0';
  }

  // Opened per line: the host can be killed between any two lines, and a handle held open across
  // that would lose whatever was buffered, which is always the interesting part.
  const HANDLE file = CreateFileA(kPath, FILE_APPEND_DATA, FILE_SHARE_READ | FILE_SHARE_WRITE, nullptr,
                                  OPEN_ALWAYS, FILE_ATTRIBUTE_NORMAL, nullptr);
  if (file == INVALID_HANDLE_VALUE) return;
  DWORD ignored = 0;
  WriteFile(file, line, static_cast<DWORD>(strlen(line)), &ignored, nullptr);
  CloseHandle(file);
}

long Report(const char* what, long status) {
  Trace("%s -> 0x%08lx%s", what, static_cast<unsigned long>(status), status < 0 ? "  FAILED" : "");
  return status;
}

}  // namespace agent_hardware
