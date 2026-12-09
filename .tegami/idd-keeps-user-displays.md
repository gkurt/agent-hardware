---
packages:
  agent-hardware: patch
---

### Plugging and unplugging a Windows display leaves your monitors as they were

Windows applies its saved layout for each set of monitors when the set changes; the `idd` display now puts the others back as they were, unsaved.
