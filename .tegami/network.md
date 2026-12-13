---
packages:
  agent-hardware: minor
---

### Network adapters

`plug network` makes a USB Ethernet adapter (CDC NCM) whose cable leads to a small network the agent controls. Its gateway answers DHCP, ARP, ping, IPv6 router advertisements and DNS, on a free /24 of 198.18.0.0/15 and a ULA /64. `network net1 host api` adds a name its DNS answers, `dns` overrides an answer (an address, nxdomain, servfail or no answer at all), and `flow api:443 drop` decides what a connection meets: allow, refuse or drop. `network net1 latency=300 loss=2 rate=1mbit` and `down` change the link. `get` shows the lease and what the host asked for, the queries and connections it made with the rule that decided each, and the traffic. `record net1` captures the cable as pcapng. On the host it offers only addresses by default (`--route link`). `--route domain` adds its DNS, and `--route default` the default route, which needs `--allow-default-route` outside a VM. It works on Linux through `cdc_ncm`, verified in an Ubuntu guest, and on Windows through its in-box `UsbNcm` driver, where `get` shows the adapter as Windows lists it (`os.adapter`). Under `--route domain`, names outside the network that it was not given are answered REFUSED, since Windows asks every adapter's DNS server for every name. macOS reaches it only in a guest so far. The probe gains a network scenario: the lease, getaddrinfo, TCP connections and fetch, under the agent's rules and link conditions.
