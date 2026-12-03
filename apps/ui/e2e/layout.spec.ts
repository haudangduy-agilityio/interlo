import { expect, test } from "@playwright/test";

// AC-28: no horizontal scrollbar and no overlapping top bar controls at 960 by 600 and at the
// minimum height of 560.
for (const size of [
  { width: 960, height: 600 },
  { width: 960, height: 560 },
]) {
  test(`Home fits at ${size.width} by ${size.height}`, async ({ page }) => {
    await page.setViewportSize(size);
    await page.goto("/");
    await expect(page.getByRole("heading", { name: "Today", level: 1 })).toBeVisible();

    const overflow = await page.evaluate(
      () => document.documentElement.scrollWidth - document.documentElement.clientWidth,
    );
    expect(overflow).toBeLessThanOrEqual(0);

    const boxes = await page
      .getByRole("toolbar", { name: "Meeting controls" })
      .locator("> *")
      .evaluateAll((els) =>
        els
          .map((el) => el.getBoundingClientRect())
          .filter((r) => r.width > 0)
          .map((r) => ({ left: r.left, right: r.right })),
      );
    expect(boxes.length).toBeGreaterThanOrEqual(3);
    for (let i = 1; i < boxes.length; i++) {
      expect(boxes[i].left, `control ${i} starts after control ${i - 1}`).toBeGreaterThanOrEqual(
        boxes[i - 1].right - 0.5,
      );
    }
  });
}

// TASK-290 AC-3: the sidebar brand shows the app icon, loaded, 26 by 26 px, left of the name and
// above the search box, in both colour schemes.
for (const colorScheme of ["light", "dark"] as const) {
  test.describe(`${colorScheme} scheme`, () => {
    test.use({ colorScheme });
    test("the brand icon loads at 26 px above the search box", async ({ page }) => {
      await page.goto("/");
      await expect(page.getByRole("heading", { name: "Today", level: 1 })).toBeVisible();
      const icon = page.locator(".sb .brand > img");
      await expect(icon).toHaveAttribute("src", "/interlo-icon.svg");
      await expect(icon).toBeVisible();
      await expect
        .poll(() => icon.evaluate((img: HTMLImageElement) => img.naturalWidth))
        .toBeGreaterThan(0);
      const box = await icon.boundingBox();
      const search = await page
        .getByRole("button", { name: /Search or run a command/ })
        .boundingBox();
      expect(box).not.toBeNull();
      expect(search).not.toBeNull();
      expect(box!.width).toBe(26);
      expect(box!.height).toBe(26);
      expect(box!.y + box!.height).toBeLessThanOrEqual(search!.y);
      // The name is a text node, so its on-screen box comes from a Range.
      const nameLeft = await page.locator(".sb .brand").evaluate((brand) => {
        const range = document.createRange();
        range.selectNodeContents(brand.lastChild as Node);
        return range.getBoundingClientRect().left;
      });
      expect(box!.x + box!.width).toBeLessThanOrEqual(nameLeft);
    });
  });
}

// TASK-290 AC-1: on screen, top to bottom, the entries read Home, Live meeting, Meetings,
// Workspace, Setup. DOM order alone does not prove this: CSS `order` can move a flex item.
test("the sidebar shows Workspace fourth on screen, between Meetings and Setup", async ({
  page,
}) => {
  await page.goto("/");
  await expect(page.getByRole("heading", { name: "Today", level: 1 })).toBeVisible();
  const nav = page.getByRole("navigation", { name: "Main" });
  const tops: number[] = [];
  for (const name of ["Home", "Live meeting", "Meetings", "Workspace", "Setup"]) {
    const entry = nav.getByRole("button", { name, exact: true });
    await expect(entry).toBeVisible();
    tops.push((await entry.boundingBox())!.y);
  }
  await expect(
    nav.getByRole("button", { name: "Workspace", exact: true }).locator("svg"),
  ).toBeVisible();
  for (let i = 1; i < tops.length; i++) {
    expect(tops[i], `entry ${i} is below entry ${i - 1}`).toBeGreaterThan(tops[i - 1]);
  }
});

// Real-window finding (M1-51, part B): below 760 px the sidebar became a row that clipped its
// entries, hid Settings, and the top bar ran out of the window. At every width below 960 px
// nothing may scroll sideways, every control must be inside the window, and Settings must stay
// reachable.
for (const width of [900, 760, 480, 360]) {
  test(`the shell has no clipped or hidden control at ${width} px`, async ({ page }) => {
    await page.setViewportSize({ width, height: 700 });
    await page.goto("/");
    await expect(page.getByRole("heading", { name: "Today", level: 1 })).toBeVisible();

    const page_ = await page.evaluate(() => ({
      overflow: document.documentElement.scrollWidth - document.documentElement.clientWidth,
      sidebarOverflow: (() => {
        const sb = document.querySelector<HTMLElement>(".sb");
        return sb ? sb.scrollWidth - sb.clientWidth : -1;
      })(),
      outside: [
        ...document.querySelectorAll<HTMLElement>(
          ".sb button, .sb a, [role=toolbar] button, [role=toolbar] a",
        ),
      ]
        .filter((el) => el.getBoundingClientRect().width > 0)
        .filter((el) => el.getBoundingClientRect().right > window.innerWidth + 0.5)
        .map((el) => el.textContent?.trim() || el.getAttribute("aria-label") || el.tagName),
    }));
    expect(page_.overflow, "page scrolls sideways").toBeLessThanOrEqual(0);
    expect(page_.sidebarOverflow, "sidebar scrolls sideways").toBeLessThanOrEqual(0);
    expect(page_.outside, "controls outside the window").toEqual([]);
    await expect(page.getByRole("button", { name: "Settings" })).toBeVisible();
    await expect(
      page.getByRole("navigation", { name: "Main" }).getByRole("button", { name: "Setup" }),
    ).toBeVisible();
  });
}

// TASK-272 AC-11 (D8): the Setup cards sit in two columns above 980 px and in one column at
// 980 px and below. The wireframe breakpoint is `max-width: 980px`.
async function openSetup(page: import("@playwright/test").Page, width: number) {
  await page.setViewportSize({ width, height: 800 });
  await page.goto("/");
  await page
    .getByRole("navigation", { name: "Main" })
    .getByRole("button", { name: "Setup" })
    .click();
  await expect(page.getByRole("heading", { name: "Set up Interlo", level: 1 })).toBeVisible();
  await expect(page.getByText(/of 8 ready/)).toBeVisible();
}

for (const { width, columns } of [
  { width: 1200, columns: 2 },
  { width: 981, columns: 2 },
  { width: 980, columns: 1 },
  { width: 979, columns: 1 },
  { width: 900, columns: 1 },
]) {
  test(`the Setup cards use ${columns} column(s) at ${width} px`, async ({ page }) => {
    await openSetup(page, width);
    const counts = await page
      .locator(".grid--2")
      .evaluateAll((els) =>
        els.map((el) => getComputedStyle(el).gridTemplateColumns.split(" ").length),
      );
    expect(counts).toEqual([columns, columns]);
  });
}

for (const width of [981, 960, 900]) {
  test(`the Setup page does not scroll sideways at ${width} px`, async ({ page }) => {
    await openSetup(page, width);
    const overflow = await page.evaluate(
      () => document.documentElement.scrollWidth - document.documentElement.clientWidth,
    );
    expect(overflow).toBeLessThanOrEqual(0);
  });
}

// TASK-280 AC-1: the word "Re-check" never splits at its hyphen in a fix sentence or a setup
// step. A span that wraps over two lines has two client rects, so one rect means one line. The
// first check uses the real column; the second squeezes the column until every sentence wraps,
// because the real column at these widths may not wrap the word at all.
const rechecks = (page: import("@playwright/test").Page) =>
  page.locator(".setup-fix, .steps li").evaluateAll((els) =>
    els
      .filter((el) => el.textContent?.includes("Re-check"))
      .map((el) => ({
        step: el.closest(".steps") !== null,
        rects: el.querySelector(".nobreak")?.getClientRects().length ?? 0,
      })),
  );

// The browser mock takes no option from the page, so a test that needs another setup state changes
// the served mock module. If the module changes shape, the state is not there and the test fails.
async function changeMock(page: import("@playwright/test").Page, from: string, to: string) {
  await page.route(/\/src\/ipc\/mockTransport\.ts/, async (route) => {
    const response = await route.fetch();
    await route.fulfill({ response, body: (await response.text()).replace(from, to) });
  });
}

for (const width of [1100, 981, 900]) {
  test(`Re-check stays on one line in every Setup sentence at ${width} px`, async ({ page }) => {
    // The setup steps show only with a missing virtual microphone.
    await changeMock(
      page,
      'options.devices?.[id] ?? "ok"',
      'options.devices?.[id] ?? (id === "vmic" ? "missing" : "ok")',
    );
    await openSetup(page, width);
    await page.getByRole("button", { name: "Show setup steps" }).click();
    await expect(page.locator(".steps .nobreak").first()).toBeVisible();
    for (const squeeze of [false, true]) {
      // The page CSP allows no injected style element; the style object is allowed.
      if (squeeze)
        await page
          .locator(".step__body, .steps li")
          .evaluateAll((els) =>
            els.forEach((el) => ((el as HTMLElement).style.maxWidth = "2.5rem")),
          );
      const words = await rechecks(page);
      expect(words.some((word) => word.step)).toBe(true);
      expect(words.some((word) => !word.step)).toBe(true);
      for (const word of words) {
        expect(word.rects, `Re-check has no single line (squeezed: ${squeeze})`).toBe(1);
      }
    }
  });
}

// TASK-280 AC-2 (amended): a model row that installs loses text width only by the amount its
// Installing chip is wider than the Ready chip, and a ready row reserves no extra width.
const rowWidths = (page: import("@playwright/test").Page, title: string) =>
  page
    .getByRole("region", { name: "Models" })
    .locator("li.step", { has: page.getByText(title, { exact: true }) })
    .evaluate((li) => {
      const width = (selector: string) => li.querySelector(selector)!.getBoundingClientRect().width;
      const bar = li.querySelector(":scope > .download");
      const pad = getComputedStyle(li);
      return {
        text: width(".step__body"),
        right: width(".step__act"),
        chip: width(".step__act .chip"),
        barUnderRow: bar !== null,
        bar: bar?.getBoundingClientRect().width ?? 0,
        inner: li.clientWidth - parseFloat(pad.paddingLeft) - parseFloat(pad.paddingRight),
      };
    });

for (const width of [1100, 981, 900]) {
  test(`an installing model row narrows only by its chip at ${width} px`, async ({ page }) => {
    await changeMock(
      page,
      'models.get(id)?.state ?? "missing"',
      'id === "tr" ? "downloading" : "ok"',
    );
    await openSetup(page, width);
    const ready = await rowWidths(page, "Speech recognition");
    const installing = await rowWidths(page, "Translation");
    expect(installing.barUnderRow).toBe(true);
    // The progress block spans the row, not one column of it.
    expect(Math.abs(installing.inner - installing.bar)).toBeLessThanOrEqual(1);
    expect(Math.abs(ready.right - ready.chip)).toBeLessThanOrEqual(1);
    const narrower = ready.text - installing.text;
    expect(Math.abs(narrower - (installing.chip - ready.chip))).toBeLessThanOrEqual(1);
    expect(narrower).toBeLessThanOrEqual(36);
  });
}
