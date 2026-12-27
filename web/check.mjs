import { chromium } from "playwright-core";
import assert from "node:assert/strict";
import { existsSync } from "node:fs";
const browser = await chromium.launch({
  executablePath: process.env.CHROME_PATH,
});
const base = process.env.NEXT_PUBLIC_BASE_PATH || "";
const errors = [];
try {
  for (const width of [1440, 390, 320, 768]) {
    const page = await browser.newPage({
      viewport: { width, height: 920 },
      reducedMotion: width === 1440 ? "no-preference" : "reduce",
    });
    page.setDefaultTimeout(4000);
    page.on("pageerror", (e) => errors.push(e.message));
    await page.route("**/*", (route) => {
      const url = new URL(route.request().url());
      if (url.hostname !== "test.local") return route.abort();
      const file =
        "out" +
        decodeURIComponent(url.pathname.slice(base.length)) +
        (url.pathname.endsWith("/") ? "index.html" : "");
      if (!url.pathname.startsWith(base + "/") || !existsSync(file)) {
        errors.push(url.pathname);
        return route.abort();
      }
      return route.fulfill({ path: file });
    });
    await page.goto("https://test.local" + base + "/");
    await page.evaluate(() => document.fonts.ready);
    if (process.env.SHOTS)
      await page.screenshot({
        path: ".next/test" + width + ".png",
        animations: "disabled",
      });
    for (const name of ["Búsqueda", "Código", "Tabla CSV", "Panel doble"]) {
      await page
        .locator("figcaption")
        .getByRole("button", { name, exact: true })
        .click();
      await page.locator(".window img").evaluate((img) => img.decode());
    }
    await page.locator(".window").click();
    await page.keyboard.press("ArrowRight");
    assert.equal(
      await page.locator("dialog[open] img").getAttribute("src"),
      "./media/buscar.png",
    );
    await page.keyboard.press("Escape");
    assert.equal(await page.locator("video").count(), 0);
    assert.ok(!existsSync("out/media/rastro.mp4"));
    assert.equal(await page.locator(".valley img").count(), 3);
    for (const layer of [".clouds", ".mist", ".flock"]) {
      const animated = await page
        .locator(layer)
        .evaluate((el) => el.getAnimations().length > 0);
      assert.equal(animated, width === 1440);
    }
    await page.locator(".secondary").click();
    await page.waitForURL("**/#pruebas");
    for (const [i, name] of [
      "Abrir una ventana",
      "Copiar 1.000 archivos pequeños",
      "Extraer un ZIP de 500 archivos",
    ].entries()) {
      await page.locator(".tabs button").nth(i).click();
      await page.getByText(name, { exact: true }).waitFor();
      const ready = await page.locator(".bars .ready").count();
      assert.ok(i === 0 ? ready <= 1 : ready === 0);
      assert.equal(await page.locator(".track div").count(), 3 + ready);
      const stream = page.locator(".transfer");
      assert.equal(
        await page.locator(".transfer button, .panel small").count(),
        0,
      );
      const file = stream.locator(".flyingFile:visible").first();
      if (width === 1440) {
        await stream.scrollIntoViewIfNeeded();
        await page.waitForSelector(".charts.inView");
        assert.equal(
          await file.evaluate((el) => el.getAnimations()[0].playState),
          "running",
        );
      } else {
        assert.equal(await file.evaluate((el) => el.getAnimations().length), 0);
      }
      if (process.env.SHOTS && i < 2)
        await page.locator(".charts").screenshot({
          path: ".next/testchart" + i + "-" + width + ".png",
          animations: "disabled",
        });
    }
    assert.equal(
      await page.locator('a[href$="Rastro-Instalador.exe"]').count(),
      3,
    );
    assert.equal(
      await page.evaluate(() => document.documentElement.scrollWidth),
      width,
    );
    await page.locator('footer a[href*="privacidad"]').click();
    await page
      .getByText("Política de privacidad de Rastro", { exact: true })
      .waitFor();
    await page.close();
    console.log(width, "OK");
  }
  assert.deepEqual(errors, []);
} finally {
  await browser.close();
}
