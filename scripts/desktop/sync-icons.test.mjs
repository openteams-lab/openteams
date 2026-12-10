import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import {
  copyFileSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  symlinkSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import test from 'node:test';
import { PNG } from 'pngjs';

test(
  'macOS builds an ICNS with a rounded background and transparent margins',
  { skip: process.platform !== 'darwin' },
  (t) => {
    const root = process.cwd();
    const fixture = mkdtempSync(join(tmpdir(), 'openteams-icon-test-'));
    t.after(() => rmSync(fixture, { recursive: true, force: true }));

    for (const file of [
      'scripts/desktop/sync-icons.js',
      'frontend/public/logos/openteams-logo.svg',
    ]) {
      const destination = join(fixture, file);
      mkdirSync(dirname(destination), { recursive: true });
      copyFileSync(join(root, file), destination);
    }
    symlinkSync(join(root, 'node_modules'), join(fixture, 'node_modules'), 'dir');
    execFileSync(process.execPath, ['scripts/desktop/sync-icons.js'], {
      cwd: fixture,
      stdio: 'pipe',
    });

    const iconset = join(fixture, 'openteams.iconset');
    execFileSync('iconutil', [
      '-c',
      'iconset',
      '-o',
      iconset,
      join(fixture, 'src-tauri/icons/icon.icns'),
    ]);

    for (const file of ['icon_32x32.png', 'icon_512x512@2x.png']) {
      const { width, height, data } = PNG.sync.read(
        readFileSync(join(iconset, file))
      );
      const alphaAt = (x, y) => data[(y * width + x) * 4 + 3];
      const middle = width / 2;
      const inside = width / 8;
      // Resampling can leave a few alpha levels at the edges of small icons.
      const maxMarginAlpha = 8;

      assert.equal(height, width, file);
      assert.ok(alphaAt(middle, 0) <= maxMarginAlpha, `${file} top margin`);
      assert.ok(alphaAt(0, middle) <= maxMarginAlpha, `${file} left margin`);
      assert.ok(alphaAt(middle, height - 1) <= maxMarginAlpha, `${file} bottom margin`);
      assert.ok(alphaAt(width - 1, middle) <= maxMarginAlpha, `${file} right margin`);
      assert.ok(alphaAt(inside, inside) < 128, `${file} rounded corner`);
      assert.ok(alphaAt(inside, middle) > 240, `${file} opaque background`);
    }
  }
);
