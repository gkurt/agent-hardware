// The app icon, as SVG markup, for the short videos to put on the page. It is read from packaging/icons/ (the source
// the icon's files are drawn from), so the videos show the icon as it is. Only the dev server's pages use this.

import { readFileSync } from 'node:fs';

export const icon = readFileSync(new URL('../../../packaging/icons/icon.svg', import.meta.url), 'utf8');
