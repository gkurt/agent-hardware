//
//  agent-hardware's smart card reader driver for macOS: an IFD handler (the PC/SC reader
//  driver interface, pcsc-lite's ifdhandler.h, API version 3) whose card is the
//  agent-hardware daemon.
//
//  macOS has no API for a process to make a smart card reader, but its reader service
//  (com.apple.ifdreader, part of CryptoTokenKit) still loads IFD handlers for readers that
//  are not USB devices, listed in /etc/reader.conf as pcsc-lite's pcscd did. It loads them in
//  com.apple.ifdbundle, which has library validation off, so a driver signed ad hoc loads.
//  `agent-hardware setup` installs this bundle and its reader.conf entries.
//
//  Each reader listens on a localhost TCP port (its CHANNELID). A daemon that plugs a smart
//  card connects there and is the card: the reader has a card in it exactly while that
//  connection is open, so a daemon that exits or crashes takes its card out
//  (docs/DESIGN.md, principle 7). One card a reader; another connection is told the reader
//  is busy and closed.
//
//  Messages both ways are a 2-byte big-endian length and that many bytes, as vsmartcard's
//  vpcd frames them:
//
//    on connecting, reader -> card   [1] this reader is yours, or [0] it is busy
//    reader -> card                  [0] power off, [1] power on, [2] reset: no reply
//                                    [4] the answer to reset: the card replies with its ATR
//                                    anything longer: a command APDU, answered by the
//                                    response APDU (data, SW1, SW2)
//
//  A card that does not answer within kAnswerSecs is taken out, so a stuck daemon cannot
//  hang the reader service.
//

#include <arpa/inet.h>
#include <errno.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/time.h>
#include <unistd.h>

// PC/SC's types on macOS (the SDK's PCSC.framework/Headers/wintypes.h): DWORD is 32 bits.
typedef uint32_t DWORD;
typedef uint32_t *PDWORD;
typedef uint8_t UCHAR;
typedef uint8_t *PUCHAR;
typedef char *LPSTR;
typedef long RESPONSECODE;
typedef struct {
    DWORD Protocol;
    DWORD Length;
} SCARD_IO_HEADER, *PSCARD_IO_HEADER;

// From pcsc-lite's ifdhandler.h and reader.h, which the macOS SDK does not ship.
#define IFD_SUCCESS 0
#define IFD_ERROR_TAG 600
#define IFD_ERROR_NOT_SUPPORTED 606
#define IFD_ERROR_POWER_ACTION 608
#define IFD_COMMUNICATION_ERROR 612
#define IFD_ICC_PRESENT 615
#define IFD_ICC_NOT_PRESENT 616
#define IFD_NO_SUCH_DEVICE 617
#define IFD_ERROR_INSUFFICIENT_BUFFER 618
#define IFD_POWER_UP 500
#define IFD_POWER_DOWN 501
#define IFD_RESET 502
#define TAG_IFD_ATR 0x0303
#define TAG_IFD_SLOTNUM 0x0180
#define TAG_IFD_THREAD_SAFE 0x0FAD
#define TAG_IFD_SLOTS_NUMBER 0x0FAE
#define TAG_IFD_SIMULTANEOUS_ACCESS 0x0FAF
#define SCARD_ATTR_ATR_STRING 0x00090303
#define MAX_ATR_SIZE 33

#define EXPORT __attribute__((visibility("default")))

enum { kReaders = 16, kAnswerSecs = 10, kMaxMessage = 0xFFFF };
enum { MSG_OFF = 0, MSG_ON = 1, MSG_RESET = 2, MSG_ATR = 4 };

typedef struct {
    int used;
    uint16_t port;
    int listener;
    int card;  // the connected card's socket, or -1
    UCHAR atr[MAX_ATR_SIZE];
    DWORD atr_len;
    pthread_t acceptor;
    pthread_mutex_t lock;  // card, atr: taken by every call and by the acceptor
} Reader;

static Reader readers[kReaders];
static pthread_mutex_t readers_lock = PTHREAD_MUTEX_INITIALIZER;

// The reader for a logical unit: the high 16 bits number the reader, the low ones its slot
// (pcsc-lite's ifdhandler.h), and each reader here has one slot.
static Reader *reader(DWORD lun) {
    DWORD i = lun >> 16;
    return i < kReaders && readers[i].used ? &readers[i] : NULL;
}

static int write_all(int fd, const void *buf, size_t len) {
    const uint8_t *p = buf;
    while (len > 0) {
        ssize_t n = send(fd, p, len, 0);
        if (n < 0 && errno == EINTR) continue;
        if (n <= 0) return -1;
        p += n;
        len -= (size_t)n;
    }
    return 0;
}

static int read_all(int fd, void *buf, size_t len) {
    uint8_t *p = buf;
    while (len > 0) {
        ssize_t n = recv(fd, p, len, 0);
        if (n < 0 && errno == EINTR) continue;
        if (n <= 0) return -1;
        p += n;
        len -= (size_t)n;
    }
    return 0;
}

static int send_message(int fd, const UCHAR *data, size_t len) {
    if (len > kMaxMessage) return -1;
    UCHAR head[2] = {(UCHAR)(len >> 8), (UCHAR)len};
    return write_all(fd, head, 2) == 0 && write_all(fd, data, len) == 0 ? 0 : -1;
}

// One message into `buf` (`cap` bytes); its length, or -1. A message longer than `cap` is
// read and dropped, and counts as an error.
static long recv_message(int fd, UCHAR *buf, size_t cap) {
    UCHAR head[2];
    if (read_all(fd, head, 2) != 0) return -1;
    size_t len = ((size_t)head[0] << 8) | head[1];
    if (len > cap) {
        UCHAR sink[256];
        while (len > 0) {
            size_t n = len < sizeof sink ? len : sizeof sink;
            if (read_all(fd, sink, n) != 0) return -1;
            len -= n;
        }
        return -1;
    }
    return read_all(fd, buf, len) == 0 ? (long)len : -1;
}

// Take the card out: called with the reader's lock held.
static void drop_card(Reader *r) {
    if (r->card >= 0) {
        close(r->card);
        r->card = -1;
    }
    r->atr_len = 0;
}

// Accept cards: the first connection is this reader's card until it closes; a connection
// while there is one is told the reader is busy.
static void *accept_cards(void *arg) {
    Reader *r = arg;
    for (;;) {
        int fd = accept(r->listener, NULL, NULL);
        if (fd < 0) {
            if (errno == EINTR || errno == ECONNABORTED) continue;
            return NULL;  // the listener was closed: the channel is gone
        }
        int one = 1;
        setsockopt(fd, IPPROTO_TCP, TCP_NODELAY, &one, sizeof one);
        setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &one, sizeof one);
        struct timeval answer = {kAnswerSecs, 0};
        setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &answer, sizeof answer);
        pthread_mutex_lock(&r->lock);
        int busy = r->card >= 0;
        UCHAR verdict = busy ? 0 : 1;
        if (send_message(fd, &verdict, 1) != 0 || busy) {
            close(fd);
        } else {
            r->card = fd;
            r->atr_len = 0;
        }
        pthread_mutex_unlock(&r->lock);
    }
}

// Whether the card is still connected, without blocking: a closed connection reads as EOF.
static int card_connected(Reader *r) {
    if (r->card < 0) return 0;
    UCHAR b;
    ssize_t n = recv(r->card, &b, 1, MSG_PEEK | MSG_DONTWAIT);
    if (n == 0 || (n < 0 && errno != EAGAIN && errno != EWOULDBLOCK && errno != EINTR)) {
        drop_card(r);
        return 0;
    }
    return 1;
}

EXPORT RESPONSECODE IFDHCreateChannel(DWORD Lun, DWORD Channel) {
    DWORD i = Lun >> 16;
    if (i >= kReaders || Channel == 0 || Channel > 0xFFFF) return IFD_COMMUNICATION_ERROR;
    pthread_mutex_lock(&readers_lock);
    Reader *r = &readers[i];
    if (r->used) {
        pthread_mutex_unlock(&readers_lock);
        return IFD_SUCCESS;
    }
    int fd = socket(AF_INET, SOCK_STREAM, 0);
    int one = 1;
    struct sockaddr_in addr = {.sin_len = sizeof addr, .sin_family = AF_INET, .sin_port = htons((uint16_t)Channel)};
    addr.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    if (fd < 0 || setsockopt(fd, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one) != 0 ||
        bind(fd, (struct sockaddr *)&addr, sizeof addr) != 0 || listen(fd, 4) != 0) {
        if (fd >= 0) close(fd);
        pthread_mutex_unlock(&readers_lock);
        return IFD_COMMUNICATION_ERROR;
    }
    *r = (Reader){.used = 1, .port = (uint16_t)Channel, .listener = fd, .card = -1};
    pthread_mutex_init(&r->lock, NULL);
    if (pthread_create(&r->acceptor, NULL, accept_cards, r) != 0) {
        close(fd);
        pthread_mutex_destroy(&r->lock);
        r->used = 0;
        pthread_mutex_unlock(&readers_lock);
        return IFD_COMMUNICATION_ERROR;
    }
    pthread_mutex_unlock(&readers_lock);
    return IFD_SUCCESS;
}

// DEVICENAME from reader.conf: the port, decimal or 0x hex, after an optional "host:" that
// is ignored (the reader listens on localhost only).
EXPORT RESPONSECODE IFDHCreateChannelByName(DWORD Lun, LPSTR DeviceName) {
    if (DeviceName == NULL) return IFD_COMMUNICATION_ERROR;
    const char *colon = strrchr(DeviceName, ':');
    char *end = NULL;
    unsigned long port = strtoul(colon ? colon + 1 : DeviceName, &end, 0);
    if (end == NULL || *end != '\0') return IFD_COMMUNICATION_ERROR;
    return IFDHCreateChannel(Lun, (DWORD)port);
}

EXPORT RESPONSECODE IFDHCloseChannel(DWORD Lun) {
    pthread_mutex_lock(&readers_lock);
    Reader *r = reader(Lun);
    if (r == NULL) {
        pthread_mutex_unlock(&readers_lock);
        return IFD_NO_SUCH_DEVICE;
    }
    // Closing the listener ends the acceptor's accept().
    shutdown(r->listener, SHUT_RDWR);
    close(r->listener);
    pthread_join(r->acceptor, NULL);
    pthread_mutex_lock(&r->lock);
    drop_card(r);
    pthread_mutex_unlock(&r->lock);
    pthread_mutex_destroy(&r->lock);
    r->used = 0;
    pthread_mutex_unlock(&readers_lock);
    return IFD_SUCCESS;
}

static RESPONSECODE put(PDWORD Length, PUCHAR Value, const void *data, DWORD len) {
    if (*Length < len) return IFD_ERROR_INSUFFICIENT_BUFFER;
    memcpy(Value, data, len);
    *Length = len;
    return IFD_SUCCESS;
}

EXPORT RESPONSECODE IFDHGetCapabilities(DWORD Lun, DWORD Tag, PDWORD Length, PUCHAR Value) {
    Reader *r = reader(Lun);
    if (r == NULL) return IFD_NO_SUCH_DEVICE;
    if (Length == NULL || Value == NULL) return IFD_ERROR_TAG;
    switch (Tag) {
        case TAG_IFD_ATR:
        case SCARD_ATTR_ATR_STRING: {
            pthread_mutex_lock(&r->lock);
            UCHAR atr[MAX_ATR_SIZE];
            DWORD len = r->atr_len;
            memcpy(atr, r->atr, len);
            pthread_mutex_unlock(&r->lock);
            return put(Length, Value, atr, len);
        }
        case TAG_IFD_SLOTNUM: {
            UCHAR slot = 0;
            return put(Length, Value, &slot, 1);
        }
        case TAG_IFD_SLOTS_NUMBER: {
            UCHAR slots = 1;
            return put(Length, Value, &slots, 1);
        }
        case TAG_IFD_SIMULTANEOUS_ACCESS: {
            // How many readers this driver can run at once.
            UCHAR n = kReaders;
            return put(Length, Value, &n, 1);
        }
        case TAG_IFD_THREAD_SAFE: {
            // Every call takes its reader's lock, so readers can be called at once.
            UCHAR safe = 1;
            return put(Length, Value, &safe, 1);
        }
        default:
            return IFD_ERROR_TAG;
    }
}

EXPORT RESPONSECODE IFDHSetCapabilities(DWORD Lun, DWORD Tag, DWORD Length, PUCHAR Value) {
    (void)Tag, (void)Length, (void)Value;
    return reader(Lun) ? IFD_ERROR_NOT_SUPPORTED : IFD_NO_SUCH_DEVICE;
}

// The card speaks T=1 and takes APDUs whole, so whichever protocol is chosen, there is
// nothing to negotiate.
EXPORT RESPONSECODE IFDHSetProtocolParameters(DWORD Lun, DWORD Protocol, UCHAR Flags, UCHAR PTS1, UCHAR PTS2, UCHAR PTS3) {
    (void)Protocol, (void)Flags, (void)PTS1, (void)PTS2, (void)PTS3;
    return reader(Lun) ? IFD_SUCCESS : IFD_NO_SUCH_DEVICE;
}

EXPORT RESPONSECODE IFDHPowerICC(DWORD Lun, DWORD Action, PUCHAR Atr, PDWORD AtrLength) {
    Reader *r = reader(Lun);
    if (r == NULL) return IFD_NO_SUCH_DEVICE;
    if (AtrLength) *AtrLength = 0;
    UCHAR msg;
    switch (Action) {
        case IFD_POWER_DOWN: msg = MSG_OFF; break;
        case IFD_POWER_UP: msg = MSG_ON; break;
        case IFD_RESET: msg = MSG_RESET; break;
        default: return IFD_ERROR_NOT_SUPPORTED;
    }
    pthread_mutex_lock(&r->lock);
    RESPONSECODE rc = IFD_SUCCESS;
    if (!card_connected(r)) {
        rc = Action == IFD_POWER_DOWN ? IFD_SUCCESS : IFD_ERROR_POWER_ACTION;
    } else if (send_message(r->card, &msg, 1) != 0) {
        drop_card(r);
        rc = IFD_ERROR_POWER_ACTION;
    } else if (Action == IFD_POWER_DOWN) {
        r->atr_len = 0;
    } else {
        UCHAR ask = MSG_ATR;
        long n = send_message(r->card, &ask, 1) == 0 ? recv_message(r->card, r->atr, MAX_ATR_SIZE) : -1;
        if (n <= 0) {
            drop_card(r);
            rc = IFD_ERROR_POWER_ACTION;
        } else {
            r->atr_len = (DWORD)n;
            if (Atr && AtrLength) {
                memcpy(Atr, r->atr, (size_t)n);
                *AtrLength = (DWORD)n;
            }
        }
    }
    pthread_mutex_unlock(&r->lock);
    return rc;
}

EXPORT RESPONSECODE IFDHTransmitToICC(DWORD Lun, SCARD_IO_HEADER SendPci, PUCHAR TxBuffer, DWORD TxLength, PUCHAR RxBuffer, PDWORD RxLength,
                                      PSCARD_IO_HEADER RecvPci) {
    (void)SendPci;
    Reader *r = reader(Lun);
    if (r == NULL) return IFD_NO_SUCH_DEVICE;
    if (RxLength == NULL || RxBuffer == NULL || TxBuffer == NULL) return IFD_COMMUNICATION_ERROR;
    DWORD cap = *RxLength;
    *RxLength = 0;
    // A one-byte message would be read as a power command: no APDU is that short anyway.
    if (TxLength < 4) return IFD_COMMUNICATION_ERROR;
    pthread_mutex_lock(&r->lock);
    RESPONSECODE rc = IFD_SUCCESS;
    if (!card_connected(r)) {
        rc = IFD_ICC_NOT_PRESENT;
    } else if (send_message(r->card, TxBuffer, TxLength) != 0) {
        drop_card(r);
        rc = IFD_COMMUNICATION_ERROR;
    } else {
        long n = recv_message(r->card, RxBuffer, cap);
        if (n < 2) {
            // No answer in time, a closed connection, or one too long for the caller's
            // buffer: the card is gone either way, as a card that stops talking is.
            drop_card(r);
            rc = IFD_COMMUNICATION_ERROR;
        } else {
            *RxLength = (DWORD)n;
        }
    }
    pthread_mutex_unlock(&r->lock);
    if (RecvPci) RecvPci->Protocol = SendPci.Protocol, RecvPci->Length = sizeof *RecvPci;
    return rc;
}

EXPORT RESPONSECODE IFDHControl(DWORD Lun, DWORD dwControlCode, PUCHAR TxBuffer, DWORD TxLength, PUCHAR RxBuffer, DWORD RxLength,
                                PDWORD pdwBytesReturned) {
    (void)dwControlCode, (void)TxBuffer, (void)TxLength, (void)RxBuffer, (void)RxLength;
    if (pdwBytesReturned) *pdwBytesReturned = 0;
    // No escape commands, PIN pad or other reader features.
    return reader(Lun) ? IFD_ERROR_NOT_SUPPORTED : IFD_NO_SUCH_DEVICE;
}

EXPORT RESPONSECODE IFDHICCPresence(DWORD Lun) {
    Reader *r = reader(Lun);
    if (r == NULL) return IFD_NO_SUCH_DEVICE;
    pthread_mutex_lock(&r->lock);
    int present = card_connected(r);
    pthread_mutex_unlock(&r->lock);
    return present ? IFD_ICC_PRESENT : IFD_ICC_NOT_PRESENT;
}
