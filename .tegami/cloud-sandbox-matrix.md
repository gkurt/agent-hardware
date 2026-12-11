---
packages:
  agent-hardware: patch
---

### Which devices work in which cloud sandbox

API.md has a new section, "Cloud sandboxes". It is a matrix of feature groups (pty, pulse, uinput, USB, USB audio, display and a QEMU guest) against cloud sandboxes such as GitHub Actions, E2B, Modal, Claude Code on the web, Fly.io, Vercel and Cloudflare. Each row says where its answer comes from, and how to check a sandbox yourself. A chart in README and API.md compares the device kinds each platform can plug, your own computer included. The GitHub Actions, Modal, Vercel, Fly.io (Machines and Sprites), Cloudflare and Claude Code on the web rows were run there. Modal's VM runtime has its own row, and uinput works in it. Cloudflare's microVM has KVM, so a QEMU guest runs fast there.
