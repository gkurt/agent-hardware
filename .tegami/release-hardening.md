---
packages:
  agent-hardware: patch
---

### Hardened release workflows

Every GitHub Action the workflows use is pinned to a commit SHA, and Dependabot keeps the pins current. Workflows are read-only by default. Publishing to npm and GitHub Releases waits for a reviewer's approval, in a `release` environment that npm's trusted publisher is tied to.
