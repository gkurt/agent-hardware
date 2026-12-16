//! A captive portal in front of the network, as a café's or a hotel's. An OS finds one by
//! fetching a known URL over plain HTTP and comparing the answer with the one it expects: a
//! portal answers with a redirect to its page instead. While the portal is closed the far side
//! redirects every plain-HTTP request; once it is open, it gives each check the answer its OS
//! expects, whatever `--internet` says, so an OS sees a network it can use.
//!
//! The portal's page has an Accept button, as a real one's terms do, so a test can open it the
//! way a user would. Its API (RFC 8908) says whether the network is captive; DHCP option 114
//! and the router advertisement's option 37 (RFC 8910) point to it.

use super::responder::response;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// What one connectivity check expects.
struct Check {
    host: &'static str,
    /// The path it fetches, or none for any.
    path: Option<&'static str>,
    status: u16,
    headers: &'static [(&'static str, &'static str)],
    body: &'static str,
}

/// The checks of Windows (NCSI), macOS and iOS, Android and ChromeOS, NetworkManager as
/// GNOME, Ubuntu, Fedora and Debian configure it, and Firefox. Each is the URL and answer its
/// OS documents or is seen to fetch.
const CHECKS: &[Check] = &[
    Check { host: "www.msftconnecttest.com", path: Some("/connecttest.txt"), status: 200, headers: &[], body: "Microsoft Connect Test" },
    Check { host: "ipv6.msftconnecttest.com", path: Some("/connecttest.txt"), status: 200, headers: &[], body: "Microsoft Connect Test" },
    Check { host: "www.msftncsi.com", path: Some("/ncsi.txt"), status: 200, headers: &[], body: "Microsoft NCSI" },
    Check { host: "ipv6.msftncsi.com", path: Some("/ncsi.txt"), status: 200, headers: &[], body: "Microsoft NCSI" },
    Check { host: "captive.apple.com", path: None, status: 200, headers: &[], body: "<HTML><HEAD><TITLE>Success</TITLE></HEAD><BODY>Success</BODY></HTML>" },
    Check { host: "connectivitycheck.gstatic.com", path: Some("/generate_204"), status: 204, headers: &[], body: "" },
    Check { host: "connectivitycheck.android.com", path: Some("/generate_204"), status: 204, headers: &[], body: "" },
    Check { host: "clients3.google.com", path: Some("/generate_204"), status: 204, headers: &[], body: "" },
    Check { host: "nmcheck.gnome.org", path: Some("/check_network_status.txt"), status: 200, headers: &[], body: "NetworkManager is online\n" },
    // Ubuntu's NetworkManager sets no expected body, so it looks for this header instead.
    Check { host: "connectivity-check.ubuntu.com", path: None, status: 204, headers: &[("X-NetworkManager-Status", "online")], body: "" },
    Check { host: "fedoraproject.org", path: Some("/static/hotspot.txt"), status: 200, headers: &[], body: "OK" },
    Check { host: "network-test.debian.org", path: Some("/nm"), status: 200, headers: &[], body: "NetworkManager is online\n" },
    Check { host: "detectportal.firefox.com", path: Some("/success.txt"), status: 200, headers: &[], body: "success\n" },
    Check {
        host: "detectportal.firefox.com",
        path: Some("/canonical.html"),
        status: 200,
        headers: &[],
        body: "<meta http-equiv=\"refresh\" content=\"0;url=https://support.mozilla.org/kb/captive-portal\"/>",
    },
];

/// Windows' NCSI also resolves this name and compares the addresses with these.
const NCSI_DNS: &str = "dns.msftncsi.com";
const NCSI_V4: Ipv4Addr = Ipv4Addr::new(131, 107, 255, 255);
const NCSI_V6: Ipv6Addr = Ipv6Addr::new(0xfd3e, 0x4f5a, 0x5b81, 0, 0, 0, 0, 1);

/// Whether `name` is a connectivity check's host.
pub fn is_check(name: &str) -> bool {
    CHECKS.iter().any(|c| c.host.eq_ignore_ascii_case(name))
}

/// What the far side's DNS answers for `name` when the network has a portal: the gateway for
/// the portal's own name and the checks' hosts, so their requests come to it; NCSI's DNS name
/// its expected addresses. None for any other name.
pub fn dns(name: &str, domain: &str, gateways: &[IpAddr]) -> Option<Vec<IpAddr>> {
    let name = name.trim_end_matches('.').to_ascii_lowercase();
    if name == NCSI_DNS {
        return Some(vec![IpAddr::V4(NCSI_V4), IpAddr::V6(NCSI_V6)]);
    }
    if name == format!("portal.{domain}") || is_check(&name) {
        return Some(gateways.to_vec());
    }
    None
}

/// The answer a check expects at `host` and `path`, once the portal is open: 404 for a path it
/// does not fetch.
pub fn check(host: &str, path: &str, head: bool) -> Option<(u16, Vec<u8>)> {
    if !is_check(host) {
        return None;
    }
    let found = CHECKS
        .iter()
        .find(|c| c.host.eq_ignore_ascii_case(host) && c.path.is_none_or(|p| p == path));
    Some(match found {
        Some(c) => (
            c.status,
            response(
                c.status,
                c.headers,
                "text/plain; charset=utf-8",
                c.body.as_bytes(),
                head,
                false,
            ),
        ),
        None => (
            404,
            response(
                404,
                &[],
                "text/plain; charset=utf-8",
                b"not found\n",
                head,
                false,
            ),
        ),
    })
}

/// The redirect a closed portal answers every plain-HTTP request with. 302, as most portals
/// send (RFC 9110 §15.4.3).
pub fn redirect(url: &str, head: bool) -> Vec<u8> {
    let body = format!("<a href=\"{url}\">Sign in to the network</a>\n");
    response(
        302,
        &[("Location", url), ("Cache-Control", "no-store")],
        "text/html; charset=utf-8",
        body.as_bytes(),
        head,
        false,
    )
}

/// What the portal's own host answers, at the gateway: the page, the Accept button's POST,
/// and the API. Returns the status, the response, and whether the host just accepted.
pub fn serve(open: bool, method: &str, path: &str, url: &str, head: bool) -> (u16, Vec<u8>, bool) {
    if path == "/api" {
        // RFC 8908 §5: whether the network is captive, and where its user portal is.
        let body = format!("{{\"captive\": {}, \"user-portal-url\": \"{url}\"}}", !open);
        return (
            200,
            response(
                200,
                &[("Cache-Control", "private")],
                "application/captive+json",
                body.as_bytes(),
                head,
                false,
            ),
            false,
        );
    }
    if path == "/accept" && method.eq_ignore_ascii_case("POST") {
        // See Other back to the page, which now says the network is open (RFC 9110 §15.4.4).
        return (
            303,
            response(
                303,
                &[("Location", url)],
                "text/plain; charset=utf-8",
                b"accepted\n",
                false,
                false,
            ),
            true,
        );
    }
    let page = if open {
        "<!doctype html><html><head><title>agent-hardware network</title></head><body><h1>You are online</h1><p>This network's portal is open.</p></body></html>\n".to_string()
    } else {
        "<!doctype html><html><head><title>agent-hardware network</title></head><body><h1>Sign in to the network</h1><p>This is agent-hardware's captive portal. Accept its terms to use the network.</p><form method=\"post\" action=\"/accept\"><button type=\"submit\" id=\"accept\">Accept</button></form></body></html>\n".to_string()
    };
    (
        200,
        response(
            200,
            &[("Cache-Control", "no-store")],
            "text/html; charset=utf-8",
            page.as_bytes(),
            head,
            false,
        ),
        false,
    )
}

/// The portal's URL: by its name where the host has the network's DNS, by address where it
/// does not (`--route link`).
pub fn url(by_name: bool, domain: &str, gateway: IpAddr) -> String {
    match (by_name, gateway) {
        (true, _) => format!("http://portal.{domain}/"),
        (false, IpAddr::V4(a)) => format!("http://{a}/"),
        (false, IpAddr::V6(a)) => format!("http://[{a}]/"),
    }
}
