// agent-hardware's network extension: a NetworkExtension packet tunnel provider
// (NEPacketTunnelProvider, a system extension) that is the macOS network adapter, `plug
// network --via tunnel`. macOS has no USB/IP client, so a USB network adapter cannot be
// plugged in; a packet tunnel is the way a process gets an interface (`utunN`) whose packets
// it sees, and whose addresses, routes and DNS it gives.
//
// The extension holds no network of its own. The far side is the daemon's (core's `Lan`, in
// IP mode), and this only carries packets between it and macOS:
//
//   - The daemon starts the tunnel (NETunnelProviderManager) with one option, "config": a JSON
//     object with the loopback port the daemon listens on, a token, and the tunnel's settings
//     (core's TunnelSettings: addresses, routes, DNS servers and match domains).
//   - The extension connects to 127.0.0.1:<port> and sends "AHT1" and the token, so the daemon
//     takes packets only from the tunnel it started. Loopback is not routed into the tunnel.
//   - Then each packet crosses the connection, both ways, as its length (u16, big-endian) and
//     its bytes: an IPv4 or IPv6 packet, as the tunnel carries it. In step with
//     crates/agent-hardware-macos/src/tunnel.rs.
//   - When the connection ends (unplug, `network <id> down`, or the daemon gone however it
//     went), the extension cancels the tunnel, so the interface goes with the daemon
//     (DESIGN.md, principle 7). Started with no config (from System Settings, or on demand),
//     it refuses: there is no network without a daemon.
//
// Nothing here may crash: macOS relaunches a crashed extension, and a tunnel that fails to
// stop holds the computer's routes. Failures are logged and end the tunnel.

#import <Foundation/Foundation.h>
#import <NetworkExtension/NetworkExtension.h>
#import <arpa/inet.h>
#import <netinet/in.h>
#import <netinet/tcp.h>
#import <os/log.h>
#import <sys/socket.h>
#import <poll.h>
#import <unistd.h>

/// The hello the extension sends first, then the token (in step with tunnel.rs).
static const char kHello[4] = {'A', 'H', 'T', '1'};
/// Packets handed to macOS in one writePackets call, at most.
#define BATCH 64
/// The largest packet either way: the length field's limit.
#define MAX_PACKET 65535

static os_log_t logger(void) {
    static os_log_t log;
    static dispatch_once_t once;
    dispatch_once(&once, ^{ log = os_log_create("dev.agent-hardware.tunnel", "tunnel"); });
    return log;
}

static NSError *failure(NSString *message) {
    return [NSError errorWithDomain:@"dev.agent-hardware.tunnel" code:1 userInfo:@{NSLocalizedDescriptionKey: message}];
}

/// Read exactly `len` bytes; NO when the connection ended first.
static BOOL read_exact(int fd, uint8_t *buf, size_t len) {
    size_t got = 0;
    while (got < len) {
        ssize_t n = recv(fd, buf + got, len - got, 0);
        if (n > 0) {
            got += (size_t)n;
        } else if (n < 0 && errno == EINTR) {
            continue;
        } else {
            return NO;
        }
    }
    return YES;
}

/// Write all of `len` bytes; NO when the connection ended first.
static BOOL write_all(int fd, const uint8_t *buf, size_t len) {
    size_t sent = 0;
    while (sent < len) {
        ssize_t n = send(fd, buf + sent, len - sent, 0);
        if (n > 0) {
            sent += (size_t)n;
        } else if (n < 0 && errno == EINTR) {
            continue;
        } else {
            return NO;
        }
    }
    return YES;
}

/// A blocking TCP connection to 127.0.0.1:`port`, or -1.
static int connect_loopback(uint16_t port) {
    int fd = socket(AF_INET, SOCK_STREAM, 0);
    if (fd < 0) return -1;
    int one = 1;
    // A write to a closed connection fails rather than killing the extension; each packet
    // goes as it comes.
    setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &one, sizeof one);
    setsockopt(fd, IPPROTO_TCP, TCP_NODELAY, &one, sizeof one);
    struct sockaddr_in to = {.sin_len = sizeof to, .sin_family = AF_INET, .sin_port = htons(port), .sin_addr.s_addr = htonl(INADDR_LOOPBACK)};
    if (connect(fd, (struct sockaddr *)&to, sizeof to) != 0) {
        close(fd);
        return -1;
    }
    return fd;
}

/// A JSON array's strings; nil when it is not one.
static NSArray<NSString *> *strings(id value) {
    if (![value isKindOfClass:NSArray.class]) return nil;
    for (id item in value) {
        if (![item isKindOfClass:NSString.class]) return nil;
    }
    return value;
}

/// The tunnel's settings, from core's TunnelSettings as JSON: routes are [address, mask] for
/// IPv4 and [address, prefix length] for IPv6; the unspecified address with an empty mask is
/// the default route. nil when they are malformed.
static NEPacketTunnelNetworkSettings *network_settings(NSDictionary *s) {
    if (![s isKindOfClass:NSDictionary.class]) return nil;
    // The tunnel's far end is the daemon, on this computer.
    NEPacketTunnelNetworkSettings *settings = [[NEPacketTunnelNetworkSettings alloc] initWithTunnelRemoteAddress:@"127.0.0.1"];
    if ([s[@"mtu"] isKindOfClass:NSNumber.class]) settings.MTU = s[@"mtu"];

    NSDictionary *v4 = s[@"ipv4"];
    if ([v4 isKindOfClass:NSDictionary.class]) {
        if (![v4[@"address"] isKindOfClass:NSString.class] || ![v4[@"mask"] isKindOfClass:NSString.class]) return nil;
        NEIPv4Settings *ipv4 = [[NEIPv4Settings alloc] initWithAddresses:@[v4[@"address"]] subnetMasks:@[v4[@"mask"]]];
        NSMutableArray<NEIPv4Route *> *routes = [NSMutableArray array];
        for (id route in v4[@"routes"]) {
            NSArray<NSString *> *r = strings(route);
            if (r.count != 2) return nil;
            if ([r[0] isEqualToString:@"0.0.0.0"] && [r[1] isEqualToString:@"0.0.0.0"]) {
                [routes addObject:[NEIPv4Route defaultRoute]];
            } else {
                [routes addObject:[[NEIPv4Route alloc] initWithDestinationAddress:r[0] subnetMask:r[1]]];
            }
        }
        ipv4.includedRoutes = routes;
        settings.IPv4Settings = ipv4;
    }

    NSDictionary *v6 = s[@"ipv6"];
    if ([v6 isKindOfClass:NSDictionary.class]) {
        if (![v6[@"address"] isKindOfClass:NSString.class] || ![v6[@"prefix"] isKindOfClass:NSNumber.class]) return nil;
        NEIPv6Settings *ipv6 = [[NEIPv6Settings alloc] initWithAddresses:@[v6[@"address"]] networkPrefixLengths:@[v6[@"prefix"]]];
        NSMutableArray<NEIPv6Route *> *routes = [NSMutableArray array];
        for (id route in v6[@"routes"]) {
            if (![route isKindOfClass:NSArray.class] || [route count] != 2) return nil;
            NSString *address = route[0];
            NSNumber *prefix = route[1];
            if (![address isKindOfClass:NSString.class] || ![prefix isKindOfClass:NSNumber.class]) return nil;
            if (prefix.intValue == 0) {
                [routes addObject:[NEIPv6Route defaultRoute]];
            } else {
                [routes addObject:[[NEIPv6Route alloc] initWithDestinationAddress:address networkPrefixLength:prefix]];
            }
        }
        ipv6.includedRoutes = routes;
        settings.IPv6Settings = ipv6;
    }

    NSDictionary *dns = s[@"dns"];
    if ([dns isKindOfClass:NSDictionary.class]) {
        NSArray<NSString *> *servers = strings(dns[@"servers"]);
        NSArray<NSString *> *match = strings(dns[@"match_domains"]);
        NSArray<NSString *> *search = strings(dns[@"search_domains"]);
        if (servers.count == 0 || !match || !search) return nil;
        NEDNSSettings *d = [[NEDNSSettings alloc] initWithServers:servers];
        // Empty: every name, as the computer's whole DNS (the tunnel then has the default
        // route too). Otherwise only names under these, as systemd-resolved routes a domain.
        d.matchDomains = match.count ? match : nil;
        d.searchDomains = search;
        settings.DNSSettings = d;
    }
    return settings;
}

/// One connection to the daemon. The descriptor is closed when the last holder lets go of it:
/// the provider, the relay thread and the packet callbacks each hold it, so none of them ever
/// reads, writes or shuts down a descriptor number that has since been given to the next
/// tunnel's connection. Ending the tunnel only shuts it down, and marks it ended, so that
/// its relays tell the tunnel being stopped or started again from the daemon going away.
@interface AHConnection : NSObject
@property(nonatomic, readonly) int fd;
@end

@implementation AHConnection {
    _Atomic(BOOL) _ended;
}

- (instancetype)initWithFd:(int)fd {
    if ((self = [super init])) _fd = fd;
    return self;
}

- (BOOL)ended {
    return _ended;
}

- (void)shut {
    _ended = YES;
    shutdown(_fd, SHUT_RDWR);
}

- (void)dealloc {
    close(_fd);
}

@end

@interface AHTunnelProvider : NEPacketTunnelProvider
@end

@implementation AHTunnelProvider {
    /// The connection to the daemon; nil before the tunnel starts. Only the provider's own
    /// calls touch it; the relays hold the connection they were given.
    AHConnection *_connection;
}

- (void)startTunnelWithOptions:(NSDictionary<NSString *, NSObject *> *)options completionHandler:(void (^)(NSError *))completionHandler {
    id text = options[@"config"];
    if (![text isKindOfClass:NSString.class]) {
        completionHandler(failure(@"this tunnel is agent-hardware's network adapter, and starts only with `agent-hardware plug network --via tunnel`"));
        return;
    }
    NSDictionary *config = [NSJSONSerialization JSONObjectWithData:[text dataUsingEncoding:NSUTF8StringEncoding] options:0 error:nil];
    NSNumber *port = [config isKindOfClass:NSDictionary.class] ? config[@"port"] : nil;
    NSString *token = [config isKindOfClass:NSDictionary.class] ? config[@"token"] : nil;
    NEPacketTunnelNetworkSettings *settings = [config isKindOfClass:NSDictionary.class] ? network_settings(config[@"settings"]) : nil;
    if (![port isKindOfClass:NSNumber.class] || ![token isKindOfClass:NSString.class] || !settings) {
        completionHandler(failure(@"the daemon's tunnel configuration is malformed"));
        return;
    }
    // A tunnel started again (`network <id> up`) is a new session: the old connection is shut
    // down, and closed once its relays let go of it.
    [_connection shut];
    _connection = nil;
    int fd = connect_loopback(port.unsignedShortValue);
    NSData *tokenBytes = [token dataUsingEncoding:NSUTF8StringEncoding];
    if (fd < 0 || !write_all(fd, (const uint8_t *)kHello, sizeof kHello) || !write_all(fd, tokenBytes.bytes, tokenBytes.length)) {
        if (fd >= 0) close(fd);
        completionHandler(failure([NSString stringWithFormat:@"cannot reach the agent-hardware daemon on port %@", port]));
        return;
    }
    AHConnection *connection = [[AHConnection alloc] initWithFd:fd];
    _connection = connection;
    // Weakly: macOS holds the provider for as long as the tunnel runs.
    __weak AHTunnelProvider *weak = self;
    [self setTunnelNetworkSettings:settings
                 completionHandler:^(NSError *error) {
                     if (error) {
                         os_log_error(logger(), "macOS refused the tunnel's settings: %{public}@", error);
                         [connection shut];
                         completionHandler(error);
                         return;
                     }
                     [weak relayFromDaemon:connection];
                     [weak relayToDaemon:connection];
                     completionHandler(nil);
                 }];
}

/// Packets macOS sends into the tunnel, to the daemon; again after each batch.
- (void)relayToDaemon:(AHConnection *)connection {
    __weak AHTunnelProvider *weak = self;
    [self.packetFlow readPacketsWithCompletionHandler:^(NSArray<NSData *> *packets, NSArray<NSNumber *> *protocols) {
        AHTunnelProvider *provider = weak;
        // Stopped, or started again with a connection of its own.
        if (!provider || connection.ended) return;
        int fd = connection.fd;
        for (NSData *packet in packets) {
            if (packet.length == 0 || packet.length > MAX_PACKET) continue;
            uint8_t len[2] = {(uint8_t)(packet.length >> 8), (uint8_t)packet.length};
            if (!write_all(fd, len, 2) || !write_all(fd, packet.bytes, packet.length)) return;
        }
        [provider relayToDaemon:connection];
    }];
}

/// The daemon's packets, to macOS, on a thread of their own; when the connection ends, the
/// tunnel goes.
- (void)relayFromDaemon:(AHConnection *)connection {
    __weak AHTunnelProvider *weak = self;
    [NSThread detachNewThreadWithBlock:^{
        int fd = connection.fd;
        NSMutableArray<NSData *> *batch = [NSMutableArray array];
        NSMutableArray<NSNumber *> *families = [NSMutableArray array];
        uint8_t buf[MAX_PACKET];
        for (;;) {
            @autoreleasepool {
                uint8_t len[2];
                if (!read_exact(fd, len, 2)) break;
                size_t n = (size_t)len[0] << 8 | len[1];
                if (n == 0 || !read_exact(fd, buf, n)) break;
                // The packet's version is its first nibble; macOS wants it as a family.
                int version = buf[0] >> 4;
                if (version == 4 || version == 6) {
                    [batch addObject:[NSData dataWithBytes:buf length:n]];
                    [families addObject:@(version == 4 ? AF_INET : AF_INET6)];
                }
                // Hand them over once nothing more is waiting, or a batch is full.
                struct pollfd more = {.fd = fd, .events = POLLIN};
                if (batch.count && (batch.count >= BATCH || poll(&more, 1, 0) <= 0)) {
                    [weak.packetFlow writePackets:batch withProtocols:families];
                    [batch removeAllObjects];
                    [families removeAllObjects];
                }
            }
        }
        // Ended by the daemon, not by the tunnel stopping or starting again.
        BOOL gone = !connection.ended;
        [connection shut];
        AHTunnelProvider *provider = weak;
        if (provider && gone) {
            os_log(logger(), "the daemon's connection ended: cancelling the tunnel");
            [provider cancelTunnelWithError:failure(@"the agent-hardware daemon that runs this network went away")];
        }
    }];
}

- (void)stopTunnelWithReason:(NEProviderStopReason)reason completionHandler:(void (^)(void))completionHandler {
    // Wakes the relay thread, which then ends.
    [_connection shut];
    completionHandler();
}

@end

int main(void) {
    @autoreleasepool {
        [NEProvider startSystemExtensionMode];
    }
    dispatch_main();
}
