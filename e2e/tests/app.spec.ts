import { test, expect, Page } from '@playwright/test';
import { readFileSync } from 'node:fs';
import { gunzipSync } from 'node:zlib';

const ctJson = readFileSync('fixtures/ct.json');
const ctRaw = gunzipSync(readFileSync('fixtures/ct.i16.gz'));

const lastSlice = (page: Page) => page.evaluate(() => (window as any).__calls.filter((c: any) => c.cmd === 'get_slice').at(-1)?.args);

test.beforeEach(async ({ page }) => {
  await page.route('**/__fixture/ct.json', (r) => r.fulfill({ body: ctJson, contentType: 'application/json' }));
  await page.route('**/__fixture/ct.i16', (r) => r.fulfill({ body: ctRaw, contentType: 'application/octet-stream' }));
  await page.addInitScript({ path: 'mock-tauri.js' });
  await page.goto('/');
  await expect(page.locator('#c-bl')).toContainText('Axial  114 / 226'); // opened the study, middle slice
});

test('opens the study: series list, overlays, orientation, HUD', async ({ page }) => {
  await expect(page.locator('.series-item').first()).toContainText('Synthetic CT phantom');
  await expect(page.locator('.series-item').first()).toHaveClass(/active/);
  await expect(page.locator('#c-tl')).toContainText('PHANTOM^CT');
  await expect(page.locator('#o-top')).toHaveText('A');
  await expect(page.locator('.hotbar .slot')).toHaveCount(9);
  await expect(page.locator('.hud-tip')).toContainText('Scroll');
  await expect(page.locator('#warn')).toBeHidden();
});

test('scrolling moves through slices and retires the first tip', async ({ page }) => {
  await page.locator('#viewport').hover();
  await page.mouse.wheel(0, 100); // 24 px per slice → +4
  await expect(page.locator('#c-bl')).toContainText('118 / 226');
  await expect(page.locator('.chip.on')).toContainText('118/226');
  await expect(page.locator('.hud-tip')).toContainText('Drag');
  await page.keyboard.press('Home');
  await expect(page.locator('#c-bl')).toContainText('1 / 226');
});

test('keyboard actions give instant feedback', async ({ page }) => {
  await page.keyboard.press('m');
  await expect(page.locator('.hud-toast')).toHaveText('MIP 10 mm');
  await expect(page.locator('.slot.on', { hasText: 'MIP' })).toBeVisible();
  expect((await lastSlice(page)).slab).toBe('mip');
  await page.keyboard.press('4'); // CT presets: Default, Full range, Soft tissue, Lung
  await expect(page.locator('.hud-toast')).toContainText('LUNG');
  await expect(page.locator('#c-bl')).toContainText('W 1500  L -600');
  await page.keyboard.press('i');
  await expect(page.locator('.hud-toast')).toHaveText('INVERTED');
  await expect(page.locator('#c-bl')).toContainText('INV');
  await page.keyboard.press('c');
  await expect(page.locator('.hud-toast')).toHaveText('CORONAL');
  await expect(page.locator('#o-top')).toHaveText('S');
  await page.keyboard.press('Tab');
  await expect(page.locator('.hud')).toBeHidden();
});

test('dragging sets window/level', async ({ page }) => {
  const box = (await page.locator('#viewport').boundingBox())!;
  await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2);
  await page.mouse.down();
  await page.mouse.move(box.x + box.width / 2 + 200, box.y + box.height / 2, { steps: 5 });
  await page.mouse.up();
  await expect(page.locator('#c-bl')).not.toContainText('W 400  L 40');
  await expect(page.locator('.wl')).not.toContainText('W 400  L 40');
});

test('on-device AI: load, ask, and AI slice review', async ({ page }) => {
  await expect(page.locator('#send')).toBeDisabled();
  // MedGemma asks once for Google's terms; declining keeps it unloaded
  page.once('dialog', (d) => { expect(d.message()).toContain('health-ai-developer-foundations/terms'); d.dismiss(); });
  await page.locator('#load-model').click();
  await expect(page.locator('#model-text')).toContainText('terms not accepted');
  expect(await page.evaluate(() => (window as any).__calls.some((c: any) => c.cmd === 'load_model'))).toBe(false);
  page.once('dialog', (d) => d.accept());
  await page.locator('#load-model').click();
  await expect(page.locator('#model-text')).toContainText('Metal');
  await page.locator('#question').fill('What is this?');
  await page.locator('#question').press('Enter');
  await expect(page.locator('.msg.bot b')).toHaveText('Liver');
  await expect(page.locator('.msg.bot .actions')).toBeVisible();

  await page.locator('#sweep').click();
  const finding = page.locator('.findings button');
  await expect(finding).toHaveText('Axial 110');
  await expect(page.locator('.tick')).toHaveCount(1);
  await expect(page.locator('.msg.bot').last()).toContainText('The model listed 1 slice to look at');
  await finding.click();
  await expect(page.locator('#c-bl')).toContainText('110 / 226');
});

test('cloud mode stays locked without a key and approval', async ({ page }) => {
  await page.getByRole('button', { name: 'Cloud', exact: true }).click();
  await expect(page.locator('#model-text')).toContainText('Add an API key');
  await expect(page.locator('#ai-notice')).toContainText('sent to Anthropic');
  await expect(page.locator('#send')).toBeDisabled();
  await expect(page.locator('#sweep')).toBeDisabled();
});

test('help and feedback dialogs', async ({ page }) => {
  await page.keyboard.press('?');
  await expect(page.locator('#shortcuts')).toBeVisible();
  await page.keyboard.press('Escape');
  await page.locator('#feedback-btn').click();
  await expect(page.locator('#feedback')).toBeVisible();
  await page.locator('#feedback textarea').fill('Add hanging protocols');
  await page.getByRole('button', { name: 'Open in browser' }).click();
  await expect
    .poll(() => page.evaluate(() => (window as any).__calls.find((c: any) => c.cmd === 'open_url')?.args.url))
    .toContain('/issues/new?title=%5BFeature%20request%5D%20Add%20hanging%20protocols');
});

const saved = (page: Page) => page.evaluate(() => ((window as any).__saved || []).map((f: any) => f.name));

test('MPR layout with crosshair navigation', async ({ page }) => {
  await page.keyboard.press('f');
  await expect(page.locator('.pane:visible')).toHaveCount(3);
  await expect(page.locator('#c-bl-1')).toContainText('Coronal');
  await expect(page.locator('#c-bl-2')).toContainText('Sagittal');
  const before = await page.locator('#c-bl-1').innerText();
  await page.keyboard.press('x');
  const box = (await page.locator('#pane').boundingBox())!;
  await page.mouse.click(box.x + box.width * 0.3, box.y + box.height * 0.3);
  await expect(page.locator('#c-bl-1')).not.toHaveText(before); // the coronal pane followed the click
  await page.locator('#layout-single').click();
  await expect(page.locator('.pane:visible')).toHaveCount(1);
});

test('compare with the prior study scrolls both, linked', async ({ page }) => {
  await page.keyboard.press('p');
  await expect(page.locator('#pane-1')).toBeVisible();
  await expect(page.locator('.series-item.compare')).toContainText('Prior CT');
  await expect(page.locator('#c-bl-1')).toContainText('114 / 226');
  await page.locator('#pane').hover();
  await page.mouse.wheel(0, 100);
  await expect(page.locator('#c-bl')).toContainText('118 / 226');
  await expect(page.locator('#c-bl-1')).toContainText('118 / 226');
});

test('key images, measurements and exports', async ({ page }) => {
  await page.keyboard.press('k');
  await expect(page.locator('.key-badge').first()).toBeVisible();
  await page.keyboard.press('l');
  const box = (await page.locator('#pane').boundingBox())!;
  await page.mouse.move(box.x + 300, box.y + 300);
  await page.mouse.down();
  await page.mouse.move(box.x + 420, box.y + 340, { steps: 4 });
  await page.mouse.up();
  await page.keyboard.press('Control+e');
  await expect(page.locator('#saved')).toContainText('DICOM Viewer Axial 114');
  await page.locator('#export').selectOption('measurements');
  await expect.poll(() => saved(page)).toContainEqual(expect.stringMatching(/^DICOM Viewer measurements .*\.csv$/));
  await page.locator('#export').selectOption('key_images');
  await expect.poll(() => saved(page)).toContainEqual(expect.stringMatching(/^DICOM Viewer key 1 Axial 114 .*\.png$/));
});

test('command palette and agent', async ({ page }) => {
  await page.keyboard.press('Control+k');
  await page.locator('#palette-input').fill('mpr');
  await page.locator('#palette-input').press('Enter');
  await expect(page.locator('.pane:visible')).toHaveCount(3);
  await page.locator('#layout-single').click();

  page.on('dialog', (d) => d.accept()); // the agent asks before saving files
  await page.keyboard.press('Control+k');
  await page.locator('#palette-input').fill('show slice 40 in lung window and save a png');
  await expect(page.locator('#palette li.ask')).toContainText('Ask DICOM Viewer');
  await page.locator('#palette-input').press('Enter');
  // everyday requests are planned offline, instantly, without the model
  await expect(page.locator('#palette-msg')).toContainText('✓ goto  ✓ preset  ✓ export png');
  await expect(page.locator('#c-bl')).toContainText('40 / 226');
  await expect(page.locator('#c-bl')).toContainText('W 1500  L -600');
  await expect.poll(() => saved(page)).toContainEqual(expect.stringMatching(/^DICOM Viewer Axial 40 /));
  expect(await page.evaluate(() => (window as any).__calls.some((c: any) => c.cmd === 'plan_actions'))).toBe(false);

  // anything else goes to the model
  await page.keyboard.press('Control+k');
  await page.locator('#palette-input').fill('tidy this up for the report');
  await page.locator('#palette-input').press('Enter');
  await expect(page.locator('#palette-msg')).toContainText("I can't do that with the viewer's actions.");
  expect(await page.evaluate(() => (window as any).__calls.some((c: any) => c.cmd === 'plan_actions'))).toBe(true);
});

test('opens a Horos library found on the Mac', async ({ page }) => {
  await page.keyboard.press('Control+k');
  await page.locator('#palette-input').fill('horos');
  await expect(page.locator('#palette li').first()).toHaveText('Open your Horos library');
  await page.locator('#palette-input').press('Enter');
  await expect
    .poll(() => page.evaluate(() => (window as any).__calls.filter((c: any) => c.cmd === 'scan').at(-1)?.args.path))
    .toBe('/Users/demo/Documents/Horos Data/DATABASE.noindex');
});

test('double-click outlines a nodule and measures it', async ({ page }) => {
  await page.locator('#pane').dblclick({ position: { x: 300, y: 300 } });
  await expect(page.getByText(/Outlined: 21\.0 × 18\.0 mm/)).toBeVisible();
  const call = await page.evaluate(() => (window as any).__calls.filter((c: any) => c.cmd === 'segment_at').at(-1));
  expect(call.args.plane).toBe('axial');
});

test('looks right', async ({ page }) => {
  test.skip(process.platform !== 'darwin', 'screenshot baselines are recorded on macOS');
  await page.locator('#viewport').hover({ position: { x: 5, y: 5 } });
  await expect(page.locator('#viewport')).toHaveScreenshot('viewport.png', { animations: 'disabled', mask: [page.locator('.hud-toast')] });
});

test('first run: welcome screen explains the AI sizes and asks for the not-for-diagnostic-use acknowledgement', async ({ page }) => {
  await page.evaluate(() => localStorage.removeItem('dicom-viewer'));
  await page.goto('/#welcome');
  await page.reload(); // a hash change alone doesn't restart the app
  const w = page.locator('#welcome');
  await expect(w).toBeVisible();
  const rows = w.locator('.sizes li');
  await expect(rows).toHaveCount(4);
  await expect(rows.nth(1)).toContainText('Trained on CT, MRI and X-ray');
  await expect(rows.nth(1)).toContainText('Downloaded · 8.6 GB');
  await expect(rows.nth(3)).toContainText('This Mac has 16 GB of memory: too little for this size.');
  await expect(rows.nth(3).getByRole('button', { name: 'Download and use' })).toBeDisabled();
  await rows.nth(0).getByRole('button', { name: 'Download and use' }).click();
  await expect.poll(() => page.evaluate(() => (window as any).__calls.filter((c: any) => c.cmd === 'load_model').at(-1)?.args.modelId)).toBe('Qwen/Qwen3-VL-2B-Instruct');
  const start = w.getByRole('button', { name: 'Get started' });
  await expect(start).toBeDisabled();
  await w.getByText('I understand this viewer is not for diagnostic use').click();
  await start.click();
  await expect(w).toBeHidden();
  expect(await page.evaluate(() => JSON.parse(localStorage.getItem('dicom-viewer') || '{}').onboarded)).toBe(true);
});

test('cloud with any provider: a hospital’s own GPU server, no key needed; approval is per provider', async ({ page }) => {
  await page.locator('#settings-btn').click();
  await page.locator('#cloud-provider').selectOption('own');
  await page.locator('#cloud-url').fill('https://gpu.hospital.example/v1');
  await page.locator('#cloud-model').fill('medgemma');
  await page.locator('#cloud-approved').check();
  await page.locator('#settings').getByRole('button', { name: 'Save' }).click();
  await page.getByRole('button', { name: 'Cloud', exact: true }).click();
  await expect(page.locator('#model-text')).toContainText('medgemma · your own server');
  await expect(page.locator('#ai-notice')).toContainText('sent to your own server');
  await expect(page.locator('#sweep')).toBeEnabled();
  const last = await page.evaluate(() => (window as any).__calls.filter((c: any) => c.cmd === 'set_cloud_provider').at(-1).args);
  expect(last).toEqual({ provider: { id: 'own', base_url: 'https://gpu.hospital.example/v1', model: 'medgemma' }, approved: true });

  // switching to another provider asks for approval again
  await page.locator('#settings-btn').click();
  await page.locator('#cloud-provider').selectOption('openai');
  await expect(page.locator('#cloud-url')).toHaveValue('https://api.openai.com/v1');
  await expect(page.locator('#cloud-approved')).not.toBeChecked();
});
