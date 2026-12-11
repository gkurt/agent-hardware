---
packages:
  agent-hardware: patch
---

### Hardened releases

Every release archive now comes with an SBOM, `<archive>.cdx.json`: the crates it is built from, as CycloneDX, attested to the archive. `checksums.txt` gets a provenance attestation of its own. serde_json moves to 1.0.157, past two advisories, and serde off a yanked release.

Behind the release: every GitHub Action is pinned to a commit SHA, workflows are read-only by default, and publishing waits for a reviewer in a `release` environment that npm's trusted publisher is tied to. CI audits the dependencies with cargo-deny and bun audit, and Dependabot keeps actions, crates and packages current.
