#!/usr/bin/env python3
"""A fake tailscaled LocalAPI on a unix socket, with a made-up tailnet.

Used for UI development and README screenshots without touching a real
tailnet:

    python3 tools/mock-tailscaled.py /tmp/mock.sock &
    TS_SOCKET=/tmp/mock.sock cargo run -p tailscale-gui

Set MOCK_SLOW_PUT=1 to throttle Taildrop uploads so progress is visible.

Only the read endpoints the app uses are implemented; writes succeed and are
ignored. Everything here is fictional.
"""

import json
import os
import socketserver
import sys
import time
from http.server import BaseHTTPRequestHandler

SUFFIX = "tail1234.ts.net"
NOW = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())


def peer(i, host, os_, ip, online=True, direct=None, relay="fra", exit_option=False,
         taildrop=True, routes=None, location=None, dns=None, tags=None, user=1):
    v6 = "fd7a:115c:a1e0::%x" % (0x1000 + i)
    return {
        "ID": "n%sCNTRL" % host.replace("-", "")[:10],
        "PublicKey": "nodekey:%064x" % i,
        "HostName": host,
        "DNSName": dns or "%s.%s." % (host, SUFFIX),
        "OS": os_,
        "UserID": user,
        "TailscaleIPs": [ip, v6],
        "AllowedIPs": [ip + "/32", v6 + "/128"] + (routes or []),
        "PrimaryRoutes": routes or [],
        "Tags": tags,
        "Addrs": None,
        "CurAddr": direct or "",
        "Relay": relay,
        "PeerRelay": "",
        "RxBytes": 1048576 * i if online else 0,
        "TxBytes": 524288 * i if online else 0,
        "Created": "2025-03-%02dT10:00:00Z" % (i + 1),
        "LastWrite": NOW if online else "0001-01-01T00:00:00Z",
        "LastSeen": "0001-01-01T00:00:00Z" if online else "2026-12-0%dT18:30:00Z" % (i % 9 + 1),
        "LastHandshake": NOW if online else "0001-01-01T00:00:00Z",
        "Online": online,
        "ExitNode": False,
        "ExitNodeOption": exit_option,
        "Active": bool(direct),
        "TaildropTarget": 1 if (taildrop and online) else (2 if taildrop else 0),
        "KeyExpiry": "2027-05-01T00:00:00Z",
        "Location": location,
    }


SELF = peer(0, "workstation", "linux", "100.101.12.7", direct="", relay="fra")
PEERS = [
    peer(1, "nas", "linux", "100.88.40.12", direct="192.168.1.20:41641", routes=["192.168.1.0/24"]),
    peer(2, "home-router", "linux", "100.71.3.99", direct="192.168.1.1:41641", exit_option=True, taildrop=False,
         tags=["tag:router"]),
    peer(3, "media-server", "linux", "100.92.18.5", direct="192.168.1.30:41641"),
    peer(4, "pixel-8", "android", "100.110.6.41", relay="fra"),
    peer(5, "macbook-air", "macOS", "100.97.55.2", direct="10.0.0.14:41641"),
    peer(6, "office-pc", "windows", "100.66.120.8", online=False),
    peer(7, "raspberrypi", "linux", "100.80.2.61", online=False),
    peer(8, "cloud-vps", "linux", "100.120.9.14", direct="203.0.113.7:41641", exit_option=True, taildrop=False,
         tags=["tag:server"]),
]
for i, (city, cc, country) in enumerate([("Frankfurt", "DE", "Germany"), ("Amsterdam", "NL", "Netherlands"),
                                         ("Stockholm", "SE", "Sweden"), ("New York City", "US", "USA")]):
    host = "%s-%s-wg-00%d" % (cc.lower(), city[:3].lower(), i + 1)
    p = peer(20 + i, host, "linux", "100.64.%d.%d" % (200 + i, 10 + i), relay="fra", exit_option=True,
             taildrop=False, dns="%s.mullvad.ts.net." % host,
             location={"Country": country, "CountryCode": cc, "City": city, "Priority": 50 - i})
    PEERS.append(p)

USERS = {"1": {"ID": 1, "LoginName": "alex@example.com", "DisplayName": "Alex Doe", "ProfilePicURL": ""}}

PREFS = {
    "ControlURL": "https://controlplane.tailscale.com",
    "RouteAll": True, "ExitNodeID": "", "ExitNodeIP": "", "AutoExitNode": "",
    "InternalExitNodePrior": "", "ExitNodeAllowLANAccess": True, "CorpDNS": True,
    "RunSSH": False, "RunWebClient": False, "WantRunning": True, "LoggedOut": False,
    "ShieldsUp": False, "AdvertiseTags": None, "Hostname": "", "AdvertiseRoutes": None,
    "NoSNAT": False, "NoStatefulFiltering": False, "NetfilterMode": 2,
    "OperatorUser": os.environ.get("USER", "alex"), "ProfileName": "",
    "AutoUpdate": {"Check": True, "Apply": False}, "Config": None,
}

PROFILES = [
    {"ID": "a1b2", "Name": "alex@example.com", "NodeID": SELF["ID"],
     "ControlURL": "https://controlplane.tailscale.com",
     "NetworkProfile": {"MagicDNSName": SUFFIX, "DomainName": "example.com", "DisplayName": "example.com"},
     "UserProfile": USERS["1"]},
    {"ID": "c3d4", "Name": "alex@github", "NodeID": "nOther",
     "ControlURL": "https://controlplane.tailscale.com",
     "NetworkProfile": {"MagicDNSName": "tail5678.ts.net", "DomainName": "alex.github", "DisplayName": "alex.github"},
     "UserProfile": {"ID": 2, "LoginName": "alex@github", "DisplayName": "Alex", "ProfilePicURL": ""}},
    {"ID": "e5f6", "Name": "alex@headscale", "NodeID": "nHs",
     "ControlURL": "https://headscale.example.net",
     "NetworkProfile": {"MagicDNSName": "hs.example.net", "DomainName": "homelab", "DisplayName": "homelab"},
     "UserProfile": {"ID": 3, "LoginName": "alex", "DisplayName": "alex", "ProfilePicURL": ""}},
]


def status(peers=True):
    return {
        "Version": "1.106.6", "TUN": True, "BackendState": "Running", "HaveNodeKey": True, "AuthURL": "",
        "TailscaleIPs": SELF["TailscaleIPs"], "Self": SELF, "Health": [], "MagicDNSSuffix": SUFFIX,
        "CurrentTailnet": {"Name": "example.com", "MagicDNSSuffix": SUFFIX, "MagicDNSEnabled": True},
        "CertDomains": None, "User": USERS,
        "Peer": {p["PublicKey"]: p for p in PEERS} if peers else None,
        "ClientVersion": {"RunningLatest": True},
    }


def file_targets():
    out = []
    for p in PEERS:
        if p["TaildropTarget"] == 1:
            out.append({"PeerAPIURL": "http://%s:12345" % p["TailscaleIPs"][0], "Node": {
                "StableID": p["ID"], "Name": p["DNSName"], "ComputedName": p["HostName"], "Online": True,
                "Addresses": [a + "/32" for a in p["TailscaleIPs"][:1]],
                "Hostinfo": {"Hostname": p["HostName"], "OS": p["OS"]}}})
    return out


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *a):
        pass

    def send_json(self, obj, code=200):
        body = json.dumps(obj).encode()
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        path, _, query = self.path.partition("?")
        p = path.removeprefix("/localapi/v0/")
        if p == "status":
            return self.send_json(status("peers=false" not in query))
        if p == "prefs":
            return self.send_json(PREFS)
        if p == "profiles/":
            return self.send_json(PROFILES)
        if p == "profiles/current":
            return self.send_json(PROFILES[0])
        if p == "file-targets":
            return self.send_json(file_targets())
        if p == "files/":
            if "waitsec=" in query and not query.endswith("waitsec=0"):
                time.sleep(5)
            return self.send_json([])
        if p == "suggest-exit-node":
            return self.send_json({"ID": PEERS[1]["ID"], "Name": "home-router"})
        if p == "watch-ipn-bus":
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.end_headers()
            first = {"Version": "1.106.6", "State": 6, "Prefs": PREFS, "SuggestedExitNode": PEERS[1]["ID"],
                     "Health": {"Warnings": {}}, "ClientVersion": {"RunningLatest": True}}
            self.wfile.write((json.dumps(first) + "\n").encode())
            self.wfile.flush()
            try:
                while True:
                    time.sleep(30)
                    self.wfile.write(b"{}\n")
                    self.wfile.flush()
            except OSError:
                return
        return self.send_json({"error": "not implemented in mock"}, 404)

    def do_POST(self):
        path = self.path.partition("?")[0].removeprefix("/localapi/v0/")
        if path == "ping":
            return self.send_json({"IP": "", "NodeName": "nas", "LatencySeconds": 0.0042,
                                   "Endpoint": "192.168.1.20:41641"})
        n = int(self.headers.get("Content-Length") or 0)
        # MOCK_SLOW_PUT=1 reads uploads at ~50 MB/s so progress UI can be seen.
        slow = path.startswith("file-put/") and os.environ.get("MOCK_SLOW_PUT")
        while n > 0:
            chunk = self.rfile.read(min(n, 1 << 20))
            if not chunk:
                break
            n -= len(chunk)
            if slow:
                time.sleep(0.02)
        return self.send_json(PREFS if path == "prefs" else {})

    do_PATCH = do_POST
    do_PUT = do_POST
    do_DELETE = do_POST


class Server(socketserver.ThreadingMixIn, socketserver.UnixStreamServer):
    daemon_threads = True

    def get_request(self):
        req, _ = super().get_request()
        return req, ("mock", 0)


if __name__ == "__main__":
    sock = sys.argv[1] if len(sys.argv) > 1 else "/tmp/tailscale-gui-mock.sock"
    if os.path.exists(sock):
        os.unlink(sock)
    with Server(sock, Handler) as srv:
        print("mock tailscaled listening on", sock, flush=True)
        srv.serve_forever()
