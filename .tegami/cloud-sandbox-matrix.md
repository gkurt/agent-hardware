---
packages:
  agent-hardware: patch
---

### Which devices work in which cloud sandbox

API.md has a new section, "Cloud sandboxes". It is a matrix of feature groups (pty, pulse, uinput, USB, USB audio, display and a QEMU guest) against cloud sandboxes such as GitHub Actions, E2B, Modal, Claude Code on the web, Fly.io, Vercel and Cloudflare. Each row says where its answer comes from, and how to check a sandbox yourself. The GitHub Actions, Vercel and Fly.io rows were run there.
