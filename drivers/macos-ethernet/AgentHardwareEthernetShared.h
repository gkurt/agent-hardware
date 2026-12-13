// The memory an adapter's user client shares with the daemon, which maps it
// (IOConnectMapMemory64, type 0), and the calls the daemon makes. In step with
// crates/agent-hardware-macos/src/dext.rs.
//
// Two single-producer, single-consumer rings of fixed slots carry Ethernet frames (no FCS):
// - tx: frames the host sent on the cable. The driver produces, the daemon consumes.
// - rx: frames for the host. The daemon produces, the driver consumes.
// Each ring's head and tail count slots from zero and wrap at 2^32; a slot is index % SLOTS.
// The producer writes a slot, then publishes head with release ordering; the consumer reads
// head with acquire ordering, reads the slot, then publishes tail with release ordering. Each
// index sits in a cache line of its own, as each has one writer.

#ifndef AgentHardwareEthernetShared_h
#define AgentHardwareEthernetShared_h

#include <stdint.h>

enum {
    kAHEMagic = 0x31454841, // "AHE1", little-endian
    kAHEVersion = 1,
    kAHESlots = 256,
    kAHESlotSize = 2048,
    // A slot holds a u32 length, then the frame.
    kAHEFrameMax = kAHESlotSize - 4,

    // Byte offsets in the shared memory.
    kAHEOffMagic = 0,
    kAHEOffVersion = 4,
    kAHEOffSlots = 8,
    kAHEOffSlotSize = 12,
    // Frames the host sent that the driver dropped: the tx ring was full, or a frame too long.
    kAHEOffTxDropped = 16,
    // Frames for the host the driver dropped: too long for a buffer, or the stack refused one.
    kAHEOffRxDropped = 24,
    kAHEOffTxHead = 64,
    kAHEOffTxTail = 128,
    kAHEOffRxHead = 192,
    kAHEOffRxTail = 256,
    kAHEOffTxSlots = 4096,
    kAHEOffRxSlots = kAHEOffTxSlots + kAHESlots * kAHESlotSize,
    kAHEMemorySize = kAHEOffRxSlots + kAHESlots * kAHESlotSize,
};

// ExternalMethod selectors.
enum {
    // Create the adapter. Scalar in: its MAC address, the 48 bits big-endian in the low bits.
    kAHECreate = 0,
    // The rx ring has frames: hand them to the host.
    kAHEKick = 1,
    // Set the link. Scalars in: up (0 or 1) and its speed in bits per second.
    kAHELink = 2,
};

#endif
