// Fixture verification only: these are scripted browser checks, not agent scores.
// Install playwright in a development tools directory and expose it via NODE_PATH.
const assert = require('node:assert/strict');
const path = require('node:path');
const {pathToFileURL} = require('node:url');
const {chromium} = require('playwright');

(async () => {
  const browser = await chromium.launch({headless: true, channel: 'msedge'});
  try {
    const page = await browser.newPage({viewport: {width: 1100, height: 1100}});
    const errors = [];
    page.on('pageerror', error => errors.push(error.message));
    await page.goto(pathToFileURL(path.join(__dirname, 'fixture.html')).href);
    async function start(task) {
      await page.evaluate(id => { window.benchmark.prepare(id); window.benchmark.start(); }, task);
    }
    async function result(success) {
      const row = await page.evaluate(() => window.benchmark.result());
      assert.ok(row, 'fixture must produce a result');
      assert.equal(row.success, success);
      assert.ok(row.total_ms > 0);
      assert.ok(row.first_action_ms > 0);
      assert.ok(row.first_action_ms <= row.total_ms);
      return row;
    }
    await start('fixed_button');
    await page.getByRole('button', {name: 'Ready', exact: true}).click();
    await result(true);
    await start('fixed_button');
    await page.getByRole('button', {name: 'Cancel', exact: true}).click();
    await result(false);
    await start('type_exact');
    await page.getByLabel('Message', {exact: true}).fill('Powerdive 42!');
    await page.getByLabel('Message', {exact: true}).press('Enter');
    await result(true);
    await start('type_exact');
    await page.getByLabel('Message', {exact: true}).fill('wrong');
    await page.getByLabel('Message', {exact: true}).press('Enter');
    await result(false);
    await start('scroll_target');
    await page.getByRole('button', {name: 'Row 37', exact: true}).click();
    await result(true);
    await start('multistep_form');
    await page.getByLabel('Name', {exact: true}).fill('Maple');
    await page.getByLabel('Color', {exact: true}).selectOption({label: 'Blue'});
    await page.getByLabel('Preview', {exact: true}).check();
    await page.getByRole('button', {name: 'Apply', exact: true}).click();
    await result(true);
    await start('moving_target');
    const rect = await page.locator('#stage').boundingBox();
    await page.mouse.move(rect.x + 180, rect.y + 300);
    assert.equal(await page.evaluate(() => window.benchmark.result()), null);
    await page.getByRole('button', {name: 'Catch', exact: true}).click();
    assert.ok((await result(true)).events.includes('target-moved'));
    await start('interrupted_input');
    await page.getByLabel('Note', {exact: true}).fill('Lantern');
    assert.equal(await page.getByLabel('Note', {exact: true}).inputValue(), 'Lan');
    await page.getByRole('button', {name: 'Resume', exact: true}).click();
    await page.getByLabel('Note', {exact: true}).pressSequentially('tern');
    await page.getByLabel('Note', {exact: true}).press('Enter');
    await result(true);
    assert.deepEqual(errors, []);
    console.log('PASS: six fixture tasks and two negative outcomes; no agent scores recorded.');
  } finally {
    await browser.close();
  }
})().catch(error => { console.error(error); process.exitCode = 1; });
