// Somewhere for the driver to say what it did.
//
// A UMDF driver runs inside WUDFHost with no console and no debugger attached, and when the
// framework's verifier stops the process it names the DLL, not the call. One line per step,
// appended to C:\ProgramData\agent-hardware-idd.log, turns a failure into reading.

#pragma once

namespace agent_hardware {

// Appends one line. Printf format, no newline needed. Never fails loudly: a driver that cannot
// write its log still has to run.
void Trace(const char* format, ...);

// Traces `what` with the status beside it and returns the status, so a call and its report are
// one expression.
long Report(const char* what, long status);

}  // namespace agent_hardware
