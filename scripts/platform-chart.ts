// Draws docs/images/platform-support.svg: how many of the 21 device kinds each platform can
// plug, from API.md's "Platform status" and "Cloud sandboxes". Rerun it when either changes:
//   bun scripts/platform-chart.ts

/** Where the kinds a platform can't plug on the host itself come from. */
type Guest = 'kvm' | 'emulated' | null;
type Row = { name: string; host: number; guestOnly: number; guest: Guest };

const KINDS = 21;
// A kind on the host counts in full. One reached only in a QEMU guest counts less, and less
// again when the guest is emulated, as it runs many times slower without /dev/kvm.
const WEIGHT = { kvm: 0.5, emulated: 0.25 };

const OWN: Row[] = [
  { name: 'Linux PC', host: 21, guestOnly: 0, guest: null },
  // The network adapter has no Windows backend yet, so it goes in a guest (WHPX).
  { name: 'Windows 11', host: 20, guestOnly: 1, guest: 'kvm' },
  // WSL's kernel lacks gud, so displays go in a guest. Its cdc_ncm binds the network
  // adapter, but WSL leaves the interface down, so that is checked in a guest too.
  { name: 'WSL2', host: 19, guestOnly: 2, guest: 'kvm' },
  // No HID kinds without Apple's entitlement, and the headset's sound only.
  { name: 'macOS (released app)', host: 13.5, guestOnly: 0, guest: null },
];

// pty is serial and gps, pulse is microphone and speaker, and uinput adds keyboard, mouse,
// gamepad, touchscreen and pen. linux-azure has no sound, so headset and midi go in a guest.
// The network adapter is checked only in a guest so far, so every row counts it there.
const CLOUD: Row[] = [
  { name: 'GitHub Actions (Ubuntu)', host: 18, guestOnly: 3, guest: 'kvm' },
  { name: 'Cloud VM, stock Ubuntu kernel', host: 18, guestOnly: 3, guest: 'emulated' },
  { name: 'Cloudflare Sandbox', host: 4, guestOnly: 17, guest: 'kvm' },
  { name: 'E2B', host: 9, guestOnly: 12, guest: 'emulated' },
  { name: 'Modal, VM runtime', host: 9, guestOnly: 12, guest: 'emulated' },
  { name: 'Fly.io Machines', host: 4, guestOnly: 17, guest: 'emulated' },
  { name: 'Fly.io Sprites', host: 4, guestOnly: 17, guest: 'emulated' },
  { name: 'Vercel Sandbox', host: 4, guestOnly: 17, guest: 'emulated' },
  { name: 'Modal, gVisor', host: 4, guestOnly: 17, guest: 'emulated' },
  { name: 'Claude Code on the web', host: 4, guestOnly: 17, guest: 'emulated' },
  { name: 'Codex, Replit, CodeSandbox, Cloud Shell', host: 4, guestOnly: 17, guest: 'emulated' },
];

const NOTES = [
  'Linux PC: every kind. Windows 11: every kind but the network adapter, which goes in a guest so far. Tested with agent-hardware-probe, the network adapter in a guest.',
  "macOS: no gamepad, touchscreen, pen, security key, sensors or battery, and only the headset's sound, as they need Apple's HID entitlement.",
  'QEMU guests on a Mac host are undocumented, so they score nothing.',
  'WSL2 and GitHub Actions: display or USB audio only in a guest.',
  'The cloud-VM row counts its guest as emulated, as nested KVM varies by instance.',
  'The container row: pulse is inferred, not run.',
].join(' ');

const guestPart = (r: Row) => (r.guest ? r.guestOnly * WEIGHT[r.guest] : 0);
const score = (r: Row) => r.host + guestPart(r);
CLOUD.sort((a, b) => (score(a) === score(b) ? b.host - a.host : score(b) - score(a)));

// The data-viz reference palette's first three categorical slots, which pass its CVD checks.
const COLOR = { host: '#257de0', kvm: '#00b894', emulated: '#f47230' };
const TEXT = '#191919';
const TEXT2 = '#666666';
const GRID = '#e6e6e6';
const FONT = "-apple-system, 'Segoe UI', Helvetica, Arial, sans-serif";
const [LEFT, BAR_X, BAR_W, ROW_H, BAR_H] = [24, 330, 620, 34, 18];
const WIDTH = BAR_X + BAR_W + 70;
const PER_KIND = BAR_W / KINDS;

const parts: string[] = [];
const grid: string[] = [];
const esc = (s: string) => s.replaceAll('&', '&amp;').replaceAll('<', '&lt;');
function text(x: number, y: number, s: string, size = 13, fill = TEXT, anchor = 'start', weight = 400) {
  parts.push(`<text x="${x}" y="${y}" font-size="${size}" fill="${fill}" text-anchor="${anchor}" font-weight="${weight}">${esc(s)}</text>`);
}
/** A bar segment: square at the baseline side, 4px rounded where the data ends. */
function segment(x: number, y: number, w: number, color: string, end: boolean) {
  if (w <= 0) return;
  const r = end ? Math.min(4, w / 2) : 0;
  parts.push(
    `<path d="M${x},${y} h${w - r} a${r},${r} 0 0 1 ${r},${r} v${BAR_H - 2 * r} a${r},${r} 0 0 1 -${r},${r} h-${w - r} z" fill="${color}"/>`,
  );
}
/** Greedy word wrap, by an average glyph width for the font size. */
function wrap(s: string, width: number, size: number) {
  const max = Math.floor(width / (size * 0.5));
  const lines: string[] = [];
  let line = '';
  for (const word of s.split(' ')) {
    if (line && line.length + 1 + word.length > max) {
      lines.push(line);
      line = word;
    } else {
      line = line ? `${line} ${word}` : word;
    }
  }
  return line ? [...lines, line] : lines;
}

text(LEFT, 40, 'What agent-hardware can plug in, by platform', 22, TEXT, 'start', 600);
text(
  LEFT,
  66,
  `Score out of ${KINDS} device kinds: 1 for each kind on the host itself, 0.5 for one only in a QEMU guest with KVM,`,
  13,
  TEXT2,
);
text(LEFT, 84, '0.25 for one only in an emulated guest (no /dev/kvm). Checked December 2026.', 13, TEXT2);
let lx = LEFT;
for (const [label, color] of [
  ['On the host', COLOR.host],
  ['In a QEMU guest, KVM', COLOR.kvm],
  ['In a QEMU guest, emulated', COLOR.emulated],
] as const) {
  parts.push(`<rect x="${lx}" y="104" width="12" height="12" rx="3" fill="${color}"/>`);
  text(lx + 18, 115, label);
  lx += 18 + label.length * 7.2 + 24;
}

let y = 150;
const top = y;
for (const [title, rows] of [
  ['Your own computer', OWN],
  ['Cloud sandboxes', CLOUD],
] as const) {
  text(LEFT, y + 4, title, 14, TEXT, 'start', 600);
  y += 22;
  for (const r of rows) {
    text(BAR_X - 12, y + 13, r.name, 13, TEXT, 'end');
    const hostW = r.host * PER_KIND;
    const guestW = guestPart(r) * PER_KIND;
    // A 2px surface gap separates the two segments.
    segment(BAR_X, y, hostW - (guestW > 0 ? 2 : 0), COLOR.host, guestW === 0);
    if (r.guest) segment(BAR_X + hostW, y, guestW, COLOR[r.guest], true);
    text(BAR_X + hostW + guestW + 8, y + 13, String(score(r)), 13, TEXT, 'start', 600);
    y += ROW_H;
  }
  y += 14;
}
for (let t = 0; t <= KINDS; t += 5) {
  const x = BAR_X + t * PER_KIND;
  grid.push(`<line x1="${x}" y1="${top}" x2="${x}" y2="${y - 14}" stroke="${GRID}" stroke-width="1"/>`);
  text(x, y + 2, String(t), 12, TEXT2, 'middle');
}
y += 30;
for (const line of wrap(NOTES, WIDTH - 2 * LEFT, 11.5)) {
  text(LEFT, y, line, 11.5, TEXT2);
  y += 17;
}
const height = y + 10;

const svg = `<svg xmlns="http://www.w3.org/2000/svg" width="${WIDTH}" height="${height}" viewBox="0 0 ${WIDTH} ${height}" font-family="${FONT}"><rect width="${WIDTH}" height="${height}" fill="#ffffff"/>${grid.join('')}${parts.join('')}</svg>\n`;
await Bun.write(new URL('../docs/images/platform-support.svg', import.meta.url), svg);
