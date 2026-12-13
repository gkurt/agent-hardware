// agent-hardware's Ethernet driver: see AgentHardwareEthernetDriver.iig for its shape, and
// AgentHardwareEthernetShared.h for what it shares with the daemon.
//
// The packet path follows NetworkingDriverKit's Skywalk queues: the stack submits frames to
// send on the Tx submission queue, whose data queue rings TxAvailable, and takes them back
// completed on the Tx completion queue; it lends empty buffers on the Rx submission queue,
// and takes them back filled on the Rx completion queue. Every queue runs on the driver's
// default queue, so the handlers never run at once and need no locks. Each packet taken from
// a submission queue goes back on its completion queue exactly once, or the pool runs dry.

#include <os/log.h>

#include <DriverKit/IOLib.h>
#include <DriverKit/IOUserServer.h>
#include <DriverKit/IOBufferMemoryDescriptor.h>
#include <DriverKit/IODispatchQueue.h>
#include <DriverKit/OSCollections.h>
#include <NetworkingDriverKit/NetworkingDriverKit.h>

#include "AgentHardwareEthernetDriver.h"
#include "AgentHardwareEthernetUserClient.h"
#include "AgentHardwareEthernetNIC.h"
#include "AgentHardwareEthernetShared.h"

#define LOG(fmt, ...) os_log(OS_LOG_DEFAULT, "agent-hardware ethernet: " fmt, ##__VA_ARGS__)

// The pool's buffers: one per packet, each holding a whole frame.
static const uint32_t kPoolPackets = 256;
static const uint32_t kPoolBufferSize = 2048;
// Each queue's capacity: the four together never hold more packets than the pool has.
static const uint32_t kQueueCapacity = 64;
// The only MTU the far side carries.
static const uint32_t kMTU = 1500;

struct AgentHardwareEthernetPort {
    IOBufferMemoryDescriptor *memory;
    uint8_t *base;
    ether_addr_t mac;
    bool linkUp;
    uint64_t speed;
    // The adapter, retained, once the daemon asked for it.
    AgentHardwareEthernetNIC *nic;
};

static uint32_t *index(uint8_t *base, uint32_t offset) {
    return reinterpret_cast<uint32_t *>(base + offset);
}

static void count(uint8_t *base, uint32_t offset) {
    __atomic_fetch_add(reinterpret_cast<uint64_t *>(base + offset), 1, __ATOMIC_RELAXED);
}

static MediaWord fullDuplex(MediaWord media) {
    return media | kIOUserNetworkMediaOptionFullDuplex;
}

// The medium for a link of `bps`, as a cable of that speed would be: the fastest of the
// supported ones at or below it, full duplex, and the slowest, 100baseTX, below them all (the
// real rate goes out with reportDataBandwidths).
static MediaWord mediaFor(uint64_t bps) {
    MediaWord media = kIOUserNetworkMediaEthernet100BaseTX;
    if (bps >= 10000000000ULL) {
        media = kIOUserNetworkMediaEthernet10GBaseT;
    } else if (bps >= 1000000000ULL) {
        media = kIOUserNetworkMediaEthernet1000BaseT;
    }
    return fullDuplex(media);
}

// MARK: - The driver, matched on IOUserResources

kern_return_t IMPL(AgentHardwareEthernetDriver, Start) {
    kern_return_t ret = Start(provider, SUPERDISPATCH);
    if (ret != kIOReturnSuccess) {
        return ret;
    }
    // Registered, so that an app finds it by name and opens it.
    return RegisterService();
}

kern_return_t IMPL(AgentHardwareEthernetDriver, NewUserClient) {
    // One kind of user client: IOServiceOpen's type is not read.
    (void)type;
    IOService *client = nullptr;
    kern_return_t ret = Create(this, "UserClientProperties", &client);
    if (ret != kIOReturnSuccess) {
        LOG("creating a user client failed: 0x%x", ret);
        return ret;
    }
    *userClient = OSDynamicCast(IOUserClient, client);
    if (*userClient == nullptr) {
        client->release();
        return kIOReturnError;
    }
    return kIOReturnSuccess;
}

// MARK: - The user client: one adapter

struct AgentHardwareEthernetUserClient_IVars {
    AgentHardwareEthernetPort *port;
};

bool AgentHardwareEthernetUserClient::init() {
    if (!super::init()) {
        return false;
    }
    ivars = IONewZero(AgentHardwareEthernetUserClient_IVars, 1);
    return ivars != nullptr;
}

void AgentHardwareEthernetUserClient::free() {
    if (ivars != nullptr && ivars->port != nullptr) {
        OSSafeReleaseNULL(ivars->port->nic);
        OSSafeReleaseNULL(ivars->port->memory);
        IOSafeDeleteNULL(ivars->port, AgentHardwareEthernetPort, 1);
    }
    IOSafeDeleteNULL(ivars, AgentHardwareEthernetUserClient_IVars, 1);
    super::free();
}

AgentHardwareEthernetPort *AgentHardwareEthernetUserClient::port() {
    return ivars->port;
}

kern_return_t IMPL(AgentHardwareEthernetUserClient, Start) {
    kern_return_t ret = Start(provider, SUPERDISPATCH);
    if (ret != kIOReturnSuccess) {
        return ret;
    }
    AgentHardwareEthernetPort *port = IONewZero(AgentHardwareEthernetPort, 1);
    if (port == nullptr) {
        return kIOReturnNoMemory;
    }
    ivars->port = port;
    ret = IOBufferMemoryDescriptor::Create(kIOMemoryDirectionInOut, kAHEMemorySize, 0, &port->memory);
    if (ret != kIOReturnSuccess) {
        LOG("allocating the rings failed: 0x%x", ret);
        return ret;
    }
    port->memory->SetLength(kAHEMemorySize);
    IOAddressSegment range = {};
    ret = port->memory->GetAddressRange(&range);
    if (ret != kIOReturnSuccess || range.length < kAHEMemorySize) {
        return ret != kIOReturnSuccess ? ret : kIOReturnNoMemory;
    }
    port->base = reinterpret_cast<uint8_t *>(range.address);
    __builtin_memset(port->base, 0, kAHEMemorySize);
    *index(port->base, kAHEOffMagic) = kAHEMagic;
    *index(port->base, kAHEOffVersion) = kAHEVersion;
    *index(port->base, kAHEOffSlots) = kAHESlots;
    *index(port->base, kAHEOffSlotSize) = kAHESlotSize;
    return kIOReturnSuccess;
}

kern_return_t IMPL(AgentHardwareEthernetUserClient, Stop) {
    // The adapter is this user client's child, so it was stopped first; letting go of it here
    // breaks the cycle of each retaining the other.
    if (ivars->port != nullptr) {
        OSSafeReleaseNULL(ivars->port->nic);
    }
    return Stop(provider, SUPERDISPATCH);
}

kern_return_t AgentHardwareEthernetUserClient::CopyClientMemoryForType_Impl(uint64_t type, uint64_t *options, IOMemoryDescriptor **memory) {
    if (type != 0 || ivars->port == nullptr || ivars->port->memory == nullptr) {
        return kIOReturnBadArgument;
    }
    *options = 0;
    ivars->port->memory->retain();
    *memory = ivars->port->memory;
    return kIOReturnSuccess;
}

kern_return_t AgentHardwareEthernetUserClient::ExternalMethod(uint64_t selector, IOUserClientMethodArguments *arguments,
                                                               const IOUserClientMethodDispatch *, OSObject *, void *) {
    AgentHardwareEthernetPort *port = ivars->port;
    if (port == nullptr || port->base == nullptr) {
        return kIOReturnNotReady;
    }
    switch (selector) {
    case kAHECreate: {
        if (arguments->scalarInputCount < 1) {
            return kIOReturnBadArgument;
        }
        if (port->nic != nullptr) {
            return kIOReturnExclusiveAccess;
        }
        uint64_t mac = arguments->scalarInput[0];
        for (int i = 0; i < 6; i++) {
            port->mac.octet[i] = static_cast<uint8_t>(mac >> (8 * (5 - i)));
        }
        IOService *nic = nullptr;
        kern_return_t ret = Create(this, "AgentHardwareEthernetNIC", &nic);
        if (ret != kIOReturnSuccess) {
            LOG("creating the adapter failed: 0x%x", ret);
            return ret;
        }
        port->nic = OSDynamicCast(AgentHardwareEthernetNIC, nic);
        if (port->nic == nullptr) {
            nic->release();
            return kIOReturnError;
        }
        return kIOReturnSuccess;
    }
    case kAHEKick:
    case kAHELink: {
        if (selector == kAHELink) {
            if (arguments->scalarInputCount < 2) {
                return kIOReturnBadArgument;
            }
            port->linkUp = arguments->scalarInput[0] != 0;
            port->speed = arguments->scalarInput[1];
        }
        AgentHardwareEthernetNIC *nic = port->nic;
        IODispatchQueue *queue = nic != nullptr ? nic->queue() : nullptr;
        if (queue == nullptr) {
            return kIOReturnNotReady;
        }
        // The adapter's packet queues are used only on its own queue.
        nic->retain();
        if (selector == kAHEKick) {
            queue->DispatchAsync(^{
                nic->drainRx();
                nic->release();
            });
        } else {
            queue->DispatchAsync(^{
                nic->reportLink();
                nic->release();
            });
        }
        return kIOReturnSuccess;
    }
    default:
        return kIOReturnUnsupported;
    }
}

// MARK: - The adapter

struct AgentHardwareEthernetNIC_IVars {
    AgentHardwareEthernetUserClient *client;
    AgentHardwareEthernetPort *port;
    IODispatchQueue *queue;
    IOUserNetworkPacketBufferPool *pool;
    IOUserNetworkTxSubmissionQueue *txSubmit;
    IOUserNetworkTxCompletionQueue *txComplete;
    IOUserNetworkRxSubmissionQueue *rxSubmit;
    IOUserNetworkRxCompletionQueue *rxComplete;
    IODataQueueDispatchSource *txData;
    OSAction *txAction;
    bool enabled;
    bool stopping;
};

bool AgentHardwareEthernetNIC::init() {
    if (!super::init()) {
        return false;
    }
    ivars = IONewZero(AgentHardwareEthernetNIC_IVars, 1);
    return ivars != nullptr;
}

void AgentHardwareEthernetNIC::free() {
    if (ivars != nullptr) {
        OSSafeReleaseNULL(ivars->txAction);
        OSSafeReleaseNULL(ivars->txData);
        OSSafeReleaseNULL(ivars->rxComplete);
        OSSafeReleaseNULL(ivars->rxSubmit);
        OSSafeReleaseNULL(ivars->txComplete);
        OSSafeReleaseNULL(ivars->txSubmit);
        OSSafeReleaseNULL(ivars->pool);
        OSSafeReleaseNULL(ivars->queue);
        OSSafeReleaseNULL(ivars->client);
    }
    IOSafeDeleteNULL(ivars, AgentHardwareEthernetNIC_IVars, 1);
    super::free();
}

IODispatchQueue *AgentHardwareEthernetNIC::queue() {
    return ivars->queue;
}

kern_return_t IMPL(AgentHardwareEthernetNIC, Start) {
    kern_return_t ret = Start(provider, SUPERDISPATCH);
    if (ret != kIOReturnSuccess) {
        return ret;
    }
    AgentHardwareEthernetUserClient *client = OSDynamicCast(AgentHardwareEthernetUserClient, provider);
    if (client == nullptr || client->port() == nullptr || client->port()->base == nullptr) {
        LOG("started without its user client");
        Stop(provider, SUPERDISPATCH);
        return kIOReturnNoDevice;
    }
    client->retain();
    ivars->client = client;
    ivars->port = client->port();

    IOUserNetworkPacketBufferPoolOptions options = {};
    options.packetCount = kPoolPackets;
    options.bufferCount = kPoolPackets;
    options.bufferSize = kPoolBufferSize;
    options.maxBuffersPerPacket = 1;
    // Mapped into this process, so the frames can be copied in and out of the buffers.
    options.poolFlags = PoolFlagMapToDext | PoolFlagIODirectionIn | PoolFlagIODirectionOut;

    IOUserNetworkPacketQueue *queues[4] = {};
    ret = CopyDispatchQueue(kIOServiceDefaultQueueName, &ivars->queue);
    if (ret != kIOReturnSuccess) {
        goto fail;
    }
    ret = IOUserNetworkPacketBufferPool::CreateWithOptions(this, "AgentHardwareEthernet", &options, &ivars->pool);
    if (ret != kIOReturnSuccess) {
        goto fail;
    }
    ret = IOUserNetworkTxSubmissionQueue::Create(ivars->pool, this, kQueueCapacity, 0, ivars->queue, &ivars->txSubmit);
    if (ret != kIOReturnSuccess) {
        goto fail;
    }
    ret = IOUserNetworkTxCompletionQueue::Create(ivars->pool, this, kQueueCapacity, 0, ivars->queue, &ivars->txComplete);
    if (ret != kIOReturnSuccess) {
        goto fail;
    }
    ret = IOUserNetworkRxSubmissionQueue::Create(ivars->pool, this, kQueueCapacity, 0, ivars->queue, &ivars->rxSubmit);
    if (ret != kIOReturnSuccess) {
        goto fail;
    }
    ret = IOUserNetworkRxCompletionQueue::Create(ivars->pool, this, kQueueCapacity, 0, ivars->queue, &ivars->rxComplete);
    if (ret != kIOReturnSuccess) {
        goto fail;
    }
    ret = ivars->txSubmit->CopyDataQueue(&ivars->txData);
    if (ret != kIOReturnSuccess) {
        goto fail;
    }
    ret = CreateActionTxAvailable(0, &ivars->txAction);
    if (ret != kIOReturnSuccess) {
        goto fail;
    }
    ret = ivars->txData->SetDataAvailableHandler(ivars->txAction);
    if (ret != kIOReturnSuccess) {
        goto fail;
    }
    queues[0] = ivars->txSubmit;
    queues[1] = ivars->txComplete;
    queues[2] = ivars->rxSubmit;
    queues[3] = ivars->rxComplete;
    ret = RegisterEthernetInterface(ivars->port->mac, ivars->pool, queues, 4);
    if (ret != kIOReturnSuccess) {
        goto fail;
    }
    ret = RegisterService();
    if (ret != kIOReturnSuccess) {
        goto fail;
    }
    return kIOReturnSuccess;

fail:
    LOG("starting the adapter failed: 0x%x", ret);
    // A Tx source that got its handler is cancelled, as Stop cancels it: no interface was
    // registered, so nothing waits on it.
    if (ivars->txData != nullptr) {
        ivars->txData->Cancel(^{
        });
    }
    Stop(provider, SUPERDISPATCH);
    return ret;
}

kern_return_t IMPL(AgentHardwareEthernetNIC, Stop) {
    ivars->stopping = true;
    if (ivars->txData == nullptr) {
        return Stop(provider, SUPERDISPATCH);
    }
    // Stop runs on the default queue, as the Tx handler does: the handler's source is
    // cancelled first, and the stop finishes once it is, so no handler runs after.
    provider->retain();
    ivars->txData->Cancel(^{
        Stop(provider, SUPERDISPATCH);
        provider->release();
    });
    return kIOReturnSuccess;
}

void IMPL(AgentHardwareEthernetNIC, TxAvailable) {
    (void)action;
    uint8_t *base = ivars->port->base;
    uint32_t head = __atomic_load_n(index(base, kAHEOffTxHead), __ATOMIC_RELAXED);
    // One at a time, so a packet is completed before the next is taken; until the queue is
    // empty, since the doorbell rings once for a batch.
    for (;;) {
        IOUserNetworkPacket *packet = nullptr;
        if (ivars->txSubmit->DequeuePackets(&packet, 1) != 1 || packet == nullptr) {
            break;
        }
        uint32_t length = packet->getDataLength();
        uint64_t data = packet->getDataVirtualAddress();
        uint32_t tail = __atomic_load_n(index(base, kAHEOffTxTail), __ATOMIC_ACQUIRE);
        if (ivars->stopping || data == 0 || length == 0 || length > kAHEFrameMax || head - tail >= kAHESlots) {
            // A full ring drops the frame, as a NIC's full queue does.
            count(base, kAHEOffTxDropped);
        } else {
            uint8_t *slot = base + kAHEOffTxSlots + (head % kAHESlots) * kAHESlotSize;
            __builtin_memcpy(slot, &length, 4);
            __builtin_memcpy(slot + 4, reinterpret_cast<const void *>(data + packet->getDataOffset()), length);
            head++;
            __atomic_store_n(index(base, kAHEOffTxHead), head, __ATOMIC_RELEASE);
        }
        if (ivars->txComplete->enqueuePackets(&packet, 1) != kIOReturnSuccess) {
            ivars->pool->deallocatePacket(packet);
        }
    }
}

void AgentHardwareEthernetNIC::drainRx() {
    if (!ivars->enabled || ivars->stopping) {
        return;
    }
    uint8_t *base = ivars->port->base;
    uint32_t tail = __atomic_load_n(index(base, kAHEOffRxTail), __ATOMIC_RELAXED);
    for (;;) {
        uint32_t head = __atomic_load_n(index(base, kAHEOffRxHead), __ATOMIC_ACQUIRE);
        if (head == tail) {
            break;
        }
        const uint8_t *slot = base + kAHEOffRxSlots + (tail % kAHESlots) * kAHESlotSize;
        uint32_t length = 0;
        __builtin_memcpy(&length, slot, 4);
        if (length == 0 || length > kAHEFrameMax) {
            count(base, kAHEOffRxDropped);
        } else {
            // With no buffer lent, the frame waits in the ring: the daemon kicks again while
            // the ring holds frames.
            IOUserNetworkPacket *packet = nullptr;
            if (ivars->rxSubmit->DequeuePackets(&packet, 1) != 1 || packet == nullptr) {
                break;
            }
            uint64_t data = packet->getDataVirtualAddress();
            uint16_t offset = packet->getDataOffset();
            if (data == 0 || offset + length > kPoolBufferSize) {
                count(base, kAHEOffRxDropped);
                ivars->pool->deallocatePacket(packet);
            } else {
                __builtin_memcpy(reinterpret_cast<void *>(data + offset), slot + 4, length);
                packet->setDataLength(length);
                if (ivars->rxComplete->enqueuePackets(&packet, 1) != kIOReturnSuccess) {
                    count(base, kAHEOffRxDropped);
                    ivars->pool->deallocatePacket(packet);
                }
            }
        }
        tail++;
        __atomic_store_n(index(base, kAHEOffRxTail), tail, __ATOMIC_RELEASE);
    }
}

void AgentHardwareEthernetNIC::reportLink() {
    // A link reported before the interface is enabled is dropped; enabling reports it again.
    if (!ivars->enabled || ivars->stopping) {
        return;
    }
    AgentHardwareEthernetPort *port = ivars->port;
    MediaWord media = mediaFor(port->speed);
    reportLinkStatus(port->linkUp ? kIOUserNetworkLinkStatusActive : kIOUserNetworkLinkStatusInactive, media);
    if (port->linkUp && port->speed > 0) {
        reportDataBandwidths(port->speed, port->speed, port->speed, port->speed);
    }
}

IOReturn AgentHardwareEthernetNIC::setInterfaceEnable(bool enable) {
    // The family's own work comes first: without it the stack never hands the queues a packet.
    IOReturn ret = super::setInterfaceEnable(enable);
    if (ret != kIOReturnSuccess) {
        return ret;
    }
    IOUserNetworkPacketQueue *queues[4] = { ivars->txSubmit, ivars->txComplete, ivars->rxSubmit, ivars->rxComplete };
    if (enable) {
        for (IOUserNetworkPacketQueue *q : queues) {
            q->setEnable(true);
        }
        ivars->enabled = true;
        reportLink();
        // Frames that waited in the ring while it was disabled.
        drainRx();
    } else {
        ivars->enabled = false;
        for (int i = 3; i >= 0; i--) {
            queues[i]->setEnable(false);
        }
    }
    return kIOReturnSuccess;
}

IOReturn AgentHardwareEthernetNIC::setPromiscuousModeEnable(bool) {
    // The cable carries only what the far side sends to this adapter, so there is nothing to
    // filter in or out.
    return kIOReturnSuccess;
}

IOReturn AgentHardwareEthernetNIC::setAllMulticastModeEnable(bool) {
    return kIOReturnSuccess;
}

IOReturn AgentHardwareEthernetNIC::setMulticastAddresses(const ether_addr_t *, uint32_t) {
    return kIOReturnSuccess;
}

IOReturn AgentHardwareEthernetNIC::setMaxTransferUnit(uint32_t mtu) {
    return mtu == kMTU ? kIOReturnSuccess : kIOReturnUnsupported;
}

uint32_t AgentHardwareEthernetNIC::getMaxTransferUnit() {
    return kMTU;
}

IOReturn AgentHardwareEthernetNIC::getHardwareAddress(ether_addr_t *addr) {
    *addr = ivars->port->mac;
    return kIOReturnSuccess;
}

IOReturn AgentHardwareEthernetNIC::getSupportedMediaArray(MediaWord *mediaArray, uint32_t *mediaCount) {
    // The count is the answer: the stack asks with it zero. Autoselect first, as the initial
    // medium. Four at most, as the drivers that ship write: the array's capacity is the
    // stack's, and not passed.
    const MediaWord supported[] = {
        kIOUserNetworkMediaEthernetAuto,
        fullDuplex(kIOUserNetworkMediaEthernet100BaseTX),
        fullDuplex(kIOUserNetworkMediaEthernet1000BaseT),
        fullDuplex(kIOUserNetworkMediaEthernet10GBaseT),
    };
    uint32_t n = sizeof(supported) / sizeof(supported[0]);
    for (uint32_t i = 0; i < n; i++) {
        mediaArray[i] = supported[i];
    }
    *mediaCount = n;
    return kIOReturnSuccess;
}

IOReturn AgentHardwareEthernetNIC::handleChosenMedia(MediaWord) {
    // The speed is the far side's (`rate=`), not the host's to choose.
    return kIOReturnSuccess;
}

MediaWord AgentHardwareEthernetNIC::getInitialMedia() {
    return kIOUserNetworkMediaEthernetAuto;
}

uint32_t AgentHardwareEthernetNIC::getHardwareAssists() {
    // No checksum offload or segmentation: the stack sends whole frames with their checksums.
    return 0;
}

IOReturn AgentHardwareEthernetNIC::setHardwareAssists(uint32_t, uint32_t) {
    return kIOReturnSuccess;
}

// The deprecated forms, which the family no longer calls for a driver built with this SDK.

kern_return_t IMPL(AgentHardwareEthernetNIC, SetInterfaceEnable) {
    (void)isEnable;
    return kIOReturnSuccess;
}

kern_return_t IMPL(AgentHardwareEthernetNIC, SetPromiscuousModeEnable) {
    (void)enable;
    return kIOReturnSuccess;
}

kern_return_t IMPL(AgentHardwareEthernetNIC, SetMulticastAddresses) {
    (void)addresses;
    (void)count;
    return kIOReturnSuccess;
}

kern_return_t IMPL(AgentHardwareEthernetNIC, SetAllMulticastModeEnable) {
    (void)enable;
    return kIOReturnSuccess;
}

kern_return_t IMPL(AgentHardwareEthernetNIC, SelectMediaType) {
    (void)mediaType;
    return kIOReturnSuccess;
}

kern_return_t IMPL(AgentHardwareEthernetNIC, SetWakeOnMagicPacketEnable) {
    (void)enable;
    return kIOReturnUnsupported;
}

kern_return_t IMPL(AgentHardwareEthernetNIC, SetMTU) {
    return mtu == kMTU ? kIOReturnSuccess : kIOReturnUnsupported;
}

kern_return_t IMPL(AgentHardwareEthernetNIC, GetMaxTransferUnit) {
    *mtu = kMTU;
    return kIOReturnSuccess;
}

kern_return_t IMPL(AgentHardwareEthernetNIC, SetHardwareAssists) {
    (void)hardwareAssists;
    return kIOReturnSuccess;
}

kern_return_t IMPL(AgentHardwareEthernetNIC, GetHardwareAssists) {
    *hardwareAssists = 0;
    return kIOReturnSuccess;
}
