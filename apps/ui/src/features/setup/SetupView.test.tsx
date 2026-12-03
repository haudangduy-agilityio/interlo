// @vitest-environment jsdom
import { cleanup, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { SETUP_ITEM_LABEL, setupFixText } from "../../ipc/labels";
import type { ModelsProgressEvent, SetupItem, SetupItemState, SetupStatus } from "../../ipc/types";
import { fixSentences, setupRow } from "../../shared/testing/setupRow";
import { SetupView, type SetupViewProps } from "./SetupView";

afterEach(cleanup);

const noop = () => {};

type States = Partial<Record<SetupItem["id"], SetupItemState>>;

function items(states: States, detail = (id: string) => `${id} detail`): SetupItem[] {
  const row = (id: SetupItem["id"], group: SetupItem["group"]): SetupItem => ({
    id,
    group,
    state: states[id] ?? "ok",
    detail: detail(id),
  });
  return [
    row("mic", "devices"),
    row("phones", "devices"),
    row("capture", "devices"),
    row("vmic", "virtualMicrophone"),
    row("sr", "models"),
    row("tr", "models"),
    row("enV", "models"),
    row("viV", "models"),
  ];
}

function statusOf(list: SetupItem[]): SetupStatus {
  return {
    items: list,
    canStart: list.every((i) => i.id === "phones" || i.state === "ok"),
    missingGroups: [],
  };
}

const status = (states: States) => statusOf(items(states));

function renderSetup(s: SetupStatus, props: Partial<SetupViewProps> = {}) {
  return render(
    <SetupView
      status={{ status: "done", data: s }}
      onRecheck={noop}
      onDownload={noop}
      {...props}
    />,
  );
}

const card = (name: string) => screen.getByRole("region", { name });
const kindOf = (el: HTMLElement) => el.className;
/** The right cell of a row: a chip, an action, or both. */
const cell = (row: HTMLElement) => row.querySelector(".step__act") as HTMLElement;
const circle = (row: HTMLElement) => row.querySelector(".step__n") as HTMLElement;

// ---- AC-1 ----------------------------------------------------------------------------

describe("Setup header (AC-1)", () => {
  it("has one h1 and, on the same row, a chip with the number of ready items", () => {
    renderSetup(status({}));
    const h1 = screen.getByRole("heading", { level: 1 });
    expect(h1.textContent).toBe("Set up Interlo");
    expect(screen.getAllByRole("heading", { level: 1 })).toHaveLength(1);
    const chip = within(h1.parentElement as HTMLElement).getByText("8 of 8 ready");
    expect(kindOf(chip)).toContain("chip--ok");
  });

  it("counts the ready items and turns the chip to warning when one is not ready", () => {
    renderSetup(status({ mic: "missing", viV: "installing" }));
    const chip = screen.getByText("6 of 8 ready");
    expect(kindOf(chip)).toContain("chip--warning");
    expect(kindOf(chip)).not.toContain("chip--ok");
  });

  it("counts headphones like every other item", () => {
    renderSetup(status({ phones: "missing" }));
    const chip = screen.getByText("7 of 8 ready");
    // 7 of 8 is not ready yet: the chip stays a warning until the eighth item is ready.
    expect(kindOf(chip)).toContain("chip--warning");
    expect(kindOf(chip)).not.toContain("chip--ok");
  });

  it("has no Check again or Re-check button in the header, and no banner", () => {
    renderSetup(status({ mic: "missing" }));
    const header = screen.getByRole("heading", { level: 1 }).parentElement as HTMLElement;
    expect(within(header).queryAllByRole("button")).toHaveLength(0);
    expect(screen.queryByText("Setup is complete.")).toBeNull();
    expect(screen.queryByText(/Not turned on yet/)).toBeNull();
    expect(screen.queryByText(/Check again/)).toBeNull();
  });

  it("shows no chip while the check loads", () => {
    render(<SetupView status={{ status: "loading" }} onRecheck={noop} onDownload={noop} />);
    expect(screen.queryByText(/of 8 ready/)).toBeNull();
  });
});

// ---- AC-2 ----------------------------------------------------------------------------

describe("Setup cards (AC-2)", () => {
  it("has four cards named by their h2, in two grid rows", () => {
    const { container } = renderSetup(status({}));
    const names = screen.getAllByRole("region").map((r) => r.querySelector("h2")?.textContent);
    expect(names).toEqual(["Virtual microphone", "Models", "Permissions", "Check and finish"]);
    const grids = [...container.querySelectorAll(".grid--2")];
    expect(grids).toHaveLength(2);
    const inGrid = (g: Element) =>
      [...g.querySelectorAll(":scope > section h2")].map((h) => h.textContent);
    expect(inGrid(grids[0])).toEqual(["Virtual microphone", "Models"]);
    expect(inGrid(grids[1])).toEqual(["Permissions", "Check and finish"]);
  });

  it("gives the subtitle of each card, and none to Permissions", () => {
    renderSetup(status({}));
    expect(
      within(card("Virtual microphone")).getByText(
        "Two virtual devices: one carries meeting audio in, one carries your English voice out.",
      ),
    ).toBeTruthy();
    expect(
      within(card("Models")).getByText("Downloads start only when you press the button."),
    ).toBeTruthy();
    expect(
      within(card("Check and finish")).getByText(
        "Play a test phrase through your English voice, then finish.",
      ),
    ).toBeTruthy();
    expect(card("Permissions").querySelector(".card__sub")).toBeNull();
  });
});

// ---- AC-3 ----------------------------------------------------------------------------

const ROWS = [
  ["Virtual microphone", 1, "Microphone", "Your headset mic or the Mac's microphone."],
  [
    "Virtual microphone",
    2,
    "Meeting audio: process tap or 2-channel device",
    "Carries the meeting audio into Interlo. One working route is enough.",
  ],
  [
    "Virtual microphone",
    3,
    "Virtual microphone (16 channels)",
    "Carries your English voice into the meeting. Install once with the admin password.",
  ],
  [
    "Virtual microphone",
    4,
    "Headphones",
    "Required. A speaker would loop back into the microphone.",
  ],
  ["Models", 5, "Speech recognition", "Local model, about 1.5 GB."],
  ["Models", 6, "Translation", "Local model, about 0.5 GB."],
  ["Models", 7, "English voices", "Your voice to partners."],
  ["Models", 8, "Vietnamese voices", "About 0.9 GB. Voices stay on this Mac."],
] as const;

describe("Setup rows (AC-3)", () => {
  it.each(ROWS)("%s card row %i is %s with its description", (cardName, n, title, desc) => {
    // Not ready, so the circle shows the number.
    const states = Object.fromEntries(
      ["mic", "phones", "capture", "vmic", "sr", "tr", "enV", "viV"].map((id) => [id, "missing"]),
    ) as States;
    renderSetup(status(states));
    const rows = [...card(cardName).querySelectorAll("li.step")];
    const row = rows[(n - 1) % 4] as HTMLElement;
    expect(row.querySelector(".step__title")?.textContent).toBe(title);
    expect(within(row).getByText(desc)).toBeTruthy();
    expect(circle(row).textContent).toBe(String(n));
  });

  it("keeps the order of the wireframe whatever order the shell reports", () => {
    renderSetup(statusOf(items({}).reverse()));
    const titles = [...document.querySelectorAll("li.step .step__title")].map((e) => e.textContent);
    expect(titles.slice(0, 8)).toEqual(ROWS.map((r) => r[2]));
  });

  it("puts the Non-commercial data chip on the Translation row only", () => {
    renderSetup(status({}));
    const chip = within(setupRow("Translation")).getByText("Non-commercial data");
    expect(kindOf(chip)).toContain("chip--warning");
    expect(screen.getAllByText("Non-commercial data")).toHaveLength(1);
  });
});

// ---- AC-4 ----------------------------------------------------------------------------

describe("Setup row state (AC-4)", () => {
  it("ready: a tick on the accent circle and a Ready chip, no button", () => {
    renderSetup(status({}));
    const row = setupRow("Microphone");
    expect(circle(row).className).toContain("step__n--done");
    expect(circle(row).querySelector("svg")).toBeTruthy();
    expect(circle(row).textContent).toBe("");
    expect(kindOf(within(cell(row)).getByText("Ready"))).toContain("chip--ok");
    expect(within(row).queryAllByRole("button")).toHaveLength(0);
  });

  it("installing: a warning chip with a spinner", () => {
    renderSetup(status({ capture: "installing" }));
    const row = setupRow("Meeting audio: process tap or 2-channel device");
    const chip = within(cell(row)).getByText("Installing");
    expect(kindOf(chip)).toContain("chip--warning");
    expect(chip.querySelector(".spin")).toBeTruthy();
    expect(circle(row).textContent).toBe("2");
  });

  it("error: a Problem chip and the action", () => {
    renderSetup(status({ mic: "error" }));
    const row = setupRow("Microphone");
    expect(kindOf(within(cell(row)).getByText("Problem"))).toContain("chip--error");
    expect(within(cell(row)).getByRole("button", { name: "Grant access" })).toBeTruthy();
  });

  it("missing: the action only, and the state as a word for assistive technology", () => {
    renderSetup(status({ mic: "missing" }));
    const row = setupRow("Microphone");
    expect(cell(row).querySelector(".chip")).toBeNull();
    expect(within(row).getByText("Not turned on").className).toContain("sr-only");
  });

  it.each([
    ["Microphone", "Grant access"],
    ["Meeting audio: process tap or 2-channel device", "Install"],
  ])("%s has a small disabled %s button described Not available yet", (title, name) => {
    renderSetup(status({ mic: "missing", capture: "missing" }));
    const button = within(setupRow(title)).getByRole("button", { name }) as HTMLButtonElement;
    expect(button.disabled).toBe(true);
    expect(button.className).toContain("btn--sm");
    expect(button.getAttribute("aria-describedby")).toBeTruthy();
    expect(button.title).toBe("Not available yet");
    const hint = document.getElementById(button.getAttribute("aria-describedby") as string);
    expect(hint?.textContent).toBe("Not available yet");
  });

  it("the virtual microphone row keeps the working Show setup steps button", async () => {
    renderSetup(status({ vmic: "missing" }));
    const row = setupRow("Virtual microphone (16 channels)");
    const button = within(row).getByRole("button", { name: "Show setup steps" });
    expect((button as HTMLButtonElement).disabled).toBe(false);
    expect(button.className).toContain("btn--sm");
    expect(within(row).queryByRole("button", { name: "Install" })).toBeNull();
  });

  it("the headphones row has no action in any state", () => {
    for (const state of ["ok", "missing", "installing", "error"] as const) {
      cleanup();
      renderSetup(status({ phones: state }));
      expect(within(setupRow("Headphones")).queryAllByRole("button")).toHaveLength(0);
    }
  });

  it("a missing model has a small Download button with an icon and the model name", () => {
    renderSetup(status({ sr: "missing" }));
    const button = within(setupRow("Speech recognition")).getByRole("button", {
      name: "Download Speech recognition model",
    });
    expect(button.className).toContain("btn--sm");
    expect(button.querySelector("svg")).toBeTruthy();
    expect(button.textContent).toBe("Download");
  });

  it("calls onDownload with the model id", async () => {
    const onDownload = vi.fn();
    renderSetup(status({ tr: "error" }), { onDownload });
    await userEvent.click(screen.getByRole("button", { name: "Download Translation model" }));
    expect(onDownload).toHaveBeenCalledWith("tr");
  });
});

// ---- AC-5 ----------------------------------------------------------------------------

describe("Setup row extra lines (AC-5)", () => {
  it("shows the detail as a muted line under the description", () => {
    renderSetup(status({}));
    const detail = within(setupRow("Microphone")).getByText("mic detail");
    expect(detail.className).toContain("step__detail");
    expect(detail.className).toContain("muted");
  });

  it("shows no detail line when the detail is empty", () => {
    renderSetup(statusOf(items({}, () => "")));
    expect(document.querySelector(".step__detail")).toBeNull();
  });

  it.each([
    ["Microphone", "mic"],
    ["Meeting audio: process tap or 2-channel device", "capture"],
    ["Virtual microphone (16 channels)", "vmic"],
    ["English voices", "enV"],
  ] as const)("a %s row that is not ready shows its fix sentence", (title, id) => {
    for (const state of ["missing", "installing", "error"] as const) {
      cleanup();
      renderSetup(status({ [id]: state }));
      const fix = setupFixText({ id, state });
      expect(fix.length).toBeGreaterThan(0);
      expect(fixSentences(setupRow(title))).toContain(fix);
    }
  });

  // TASK-280 AC-1: "Re-check" never breaks at its hyphen.
  it("wraps Re-check of every fix sentence in a no-break span and keeps the text", () => {
    renderSetup(status({ mic: "missing", tr: "installing", enV: "error" }));
    const sentences = [...document.querySelectorAll(".setup-fix")];
    expect(sentences.length).toBeGreaterThanOrEqual(3);
    for (const p of sentences) {
      const spans = [...p.querySelectorAll(".nobreak")];
      expect(spans.map((s) => s.textContent)).toEqual(["Re-check"]);
      expect(p.textContent).toMatch(/choose Re-check\.$/);
    }
  });

  it("wraps Re-check of the setup step in a no-break span", async () => {
    renderSetup(status({ vmic: "missing" }));
    const row = setupRow("Virtual microphone (16 channels)");
    await userEvent.click(within(row).getByRole("button", { name: "Show setup steps" }));
    const spans = [
      ...within(row).getByRole("list", { name: "Setup steps" }).querySelectorAll(".nobreak"),
    ];
    expect(spans.map((s) => s.textContent)).toEqual(["Re-check"]);
  });

  it("a ready row shows no fix sentence", () => {
    renderSetup(status({}));
    expect(document.querySelector(".setup-fix")).toBeNull();
  });

  it("fix sentences say what to do, in plain words, with Re-check", () => {
    expect(setupFixText({ id: "mic", state: "missing" })).toBe(
      "Allow microphone access for Interlo in System Settings, then choose Re-check.",
    );
    expect(setupFixText({ id: "tr", state: "error" })).toBe(
      "Download this model, then choose Re-check.",
    );
    expect(setupFixText({ id: "tr", state: "installing" })).toBe(
      "Wait until the install finishes, then choose Re-check.",
    );
  });

  it("opens the setup steps under the virtual microphone row at full width", async () => {
    renderSetup(status({ vmic: "missing" }));
    const row = setupRow("Virtual microphone (16 channels)");
    expect(within(row).queryByRole("list", { name: "Setup steps" })).toBeNull();
    await userEvent.click(within(row).getByRole("button", { name: "Show setup steps" }));
    const steps = within(row).getByRole("list", { name: "Setup steps" });
    expect(steps.parentElement).toBe(row);
    expect(within(steps).getAllByRole("listitem")).toHaveLength(3);
    expect(
      within(steps)
        .getAllByRole("listitem")
        .some((li) => /choose Re-check\.$/.test(li.textContent ?? "")),
    ).toBe(true);
    await userEvent.click(within(row).getByRole("button", { name: "Hide setup steps" }));
    expect(within(row).queryByRole("list", { name: "Setup steps" })).toBeNull();
  });

  it("labels come from ipc/labels.ts", () => {
    expect(SETUP_ITEM_LABEL.mic).toBe("Microphone");
    expect(SETUP_ITEM_LABEL.capture).toBe("Meeting audio");
    expect(SETUP_ITEM_LABEL.vmic).toBe("Virtual microphone");
  });
});

// ---- AC-6 ----------------------------------------------------------------------------

describe("Permissions card (AC-6)", () => {
  const permissionsRow = () => card("Permissions").querySelector("li.step") as HTMLElement;

  it("ready: a tick circle and a Ready chip", () => {
    renderSetup(status({}));
    const row = permissionsRow();
    expect(row.querySelector(".step__title")?.textContent).toBe("Microphone");
    expect(within(row).getByText("Needed to hear you.")).toBeTruthy();
    expect(circle(row).className).toContain("step__n--done");
    expect(kindOf(within(row).getByText("Ready"))).toContain("chip--ok");
  });

  it("missing: a ! circle and a disabled small Grant access button", () => {
    renderSetup(status({ mic: "missing" }));
    const row = permissionsRow();
    expect(circle(row).textContent).toBe("!");
    expect(circle(row).className).not.toContain("step__n--done");
    const button = within(row).getByRole("button", { name: "Grant access" }) as HTMLButtonElement;
    expect(button.disabled).toBe(true);
    expect(button.className).toContain("btn--sm");
    expect(button.getAttribute("aria-describedby")).toBeTruthy();
  });

  it("missing: says Not turned on to assistive technology, as the other rows do", () => {
    renderSetup(status({ mic: "missing" }));
    const word = within(permissionsRow()).getByText("Not turned on");
    expect(word.className).toContain("sr-only");
  });

  it("installing: a ! circle and a Granting chip", () => {
    renderSetup(status({ mic: "installing" }));
    const row = permissionsRow();
    expect(circle(row).textContent).toBe("!");
    expect(kindOf(within(row).getByText("Granting"))).toContain("chip--warning");
    expect(within(row).queryByRole("button")).toBeNull();
  });

  it("error: a ! circle, a Problem chip and the disabled Grant access button", () => {
    renderSetup(status({ mic: "error" }));
    const row = permissionsRow();
    expect(circle(row).textContent).toBe("!");
    expect(kindOf(within(row).getByText("Problem"))).toContain("chip--error");
    expect(
      (within(row).getByRole("button", { name: "Grant access" }) as HTMLButtonElement).disabled,
    ).toBe(true);
  });

  it("has an info banner with a shield icon under the row", () => {
    renderSetup(status({}));
    const text = within(card("Permissions")).getByText(
      "Network is used only for model downloads you start.",
    );
    const banner = text.closest(".banner") as HTMLElement;
    expect(banner.className).toContain("banner--info");
    expect(banner.querySelector("svg")).toBeTruthy();
  });
});

// ---- AC-7 ----------------------------------------------------------------------------

describe("Check and finish card (AC-7)", () => {
  it("has Re-check, Play test phrase and Finish setup in this order", () => {
    renderSetup(status({}));
    const buttons = within(card("Check and finish")).getAllByRole("button");
    expect(buttons.map((b) => b.textContent)).toEqual([
      "Re-check",
      "Play test phrase",
      "Finish setup",
    ]);
    expect(buttons[0].className).toContain("btn--secondary");
    expect(buttons[1].querySelector("svg")).toBeTruthy();
    expect((buttons[2] as HTMLButtonElement).disabled).toBe(true);
    expect(buttons[2].getAttribute("aria-describedby")).toBeTruthy();
    expect((buttons[0] as HTMLButtonElement).disabled).toBe(false);
  });

  const playButton = () =>
    within(card("Check and finish")).getByRole("button", {
      name: /Play test phrase|Loading voice|Playing/,
    }) as HTMLButtonElement;
  const hintOf = (button: HTMLElement) =>
    document.getElementById(button.getAttribute("aria-describedby") ?? "")?.textContent;

  // TASK-289 AC-1
  it("Play test phrase is enabled when the English voice and the headphones are ready", async () => {
    const onPlayTest = vi.fn();
    renderSetup(status({}), { onPlayTest });
    const button = playButton();
    expect(button.disabled).toBe(false);
    expect(button.textContent).toBe("Play test phrase");
    expect(button.querySelector("svg")).toBeTruthy();
    expect(button.getAttribute("aria-describedby")).toBeNull();
    expect(button.title).toBe("");
    await userEvent.click(button);
    expect(onPlayTest).toHaveBeenCalledTimes(1);
  });

  // TASK-289 AC-2
  it.each([
    ["the English voice is missing", { enV: "missing" }],
    ["the English voice is installing", { enV: "installing" }],
    ["the headphones are missing", { phones: "missing" }],
    ["the headphones have an error", { phones: "error" }],
  ] as const)("Play test phrase is disabled when %s", (_, states) => {
    renderSetup(status(states));
    const button = playButton();
    expect(button.disabled).toBe(true);
    expect(hintOf(button)).toBe("Needs the English voice model and headphones.");
  });

  // TASK-289 AC-3
  it("Play test phrase is disabled during a meeting", () => {
    renderSetup(status({}), { meetingActive: true });
    const button = playButton();
    expect(button.disabled).toBe(true);
    expect(hintOf(button)).toBe("Not available during a meeting.");
  });

  // TASK-289 AC-4, AC-5
  it.each([
    ["loading", "Loading voice…"],
    ["playing", "Playing…"],
  ] as const)("Play test phrase is disabled and reads %s", (testPhrase, text) => {
    renderSetup(status({}), { testPhrase });
    const button = playButton();
    expect(button.disabled).toBe(true);
    expect(button.textContent).toBe(text);
  });

  it("has exactly one primary button on the page, Finish setup", () => {
    const { container } = renderSetup(status({}));
    const primary = container.querySelectorAll(".btn--primary");
    expect(primary).toHaveLength(1);
    expect(primary[0].textContent).toBe("Finish setup");
  });

  it("Re-check runs the check again", async () => {
    const onRecheck = vi.fn();
    renderSetup(status({}), { onRecheck });
    await userEvent.click(screen.getByRole("button", { name: "Re-check" }));
    expect(onRecheck).toHaveBeenCalledTimes(1);
  });
});

// ---- AC-8 ----------------------------------------------------------------------------

describe("Setup states kept (AC-8)", () => {
  it("shows Checking setup while loading", () => {
    render(<SetupView status={{ status: "loading" }} onRecheck={noop} onDownload={noop} />);
    expect(screen.getByText(/Checking setup/)).toBeTruthy();
    expect(screen.getByRole("heading", { level: 1 }).textContent).toBe("Set up Interlo");
  });

  it("shows the empty state when the shell reports no items", () => {
    renderSetup(statusOf([]));
    expect(screen.getByText("Nothing to set up")).toBeTruthy();
    expect(screen.queryByText(/of 8 ready/)).toBeNull();
  });

  it("shows the error state with a retry button that checks again", async () => {
    const onRecheck = vi.fn();
    render(
      <SetupView
        status={{ status: "error", error: { code: "UNKNOWN", message: "Check failed" } }}
        onRecheck={onRecheck}
        onDownload={noop}
      />,
    );
    expect(screen.getByText("Check failed")).toBeTruthy();
    await userEvent.click(screen.getByRole("button", { name: "Retry" }));
    expect(onRecheck).toHaveBeenCalledTimes(1);
  });

  it("shows a refused download above the cards", () => {
    renderSetup(status({ sr: "missing" }), {
      error: { message: "Download refused", onDismiss: noop },
    });
    const banner = screen.getByRole("alert");
    expect(banner.textContent).toContain("Download refused");
    const first = screen.getAllByRole("region")[0];
    expect(banner.compareDocumentPosition(first) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  });

  it("shows an active download with its progress and Cancel inside its row", async () => {
    const onCancel = vi.fn();
    const event: ModelsProgressEvent = {
      id: "sr",
      receivedBytes: 50,
      totalBytes: 100,
      state: "downloading",
    };
    renderSetup(status({ sr: "installing" }), { progress: { sr: event }, onCancel });
    const row = setupRow("Speech recognition");
    expect(within(row).getByRole("progressbar").getAttribute("aria-valuenow")).toBe("50");
    await userEvent.click(
      within(row).getByRole("button", { name: "Cancel download Speech recognition model" }),
    );
    expect(onCancel).toHaveBeenCalledWith("sr");
  });

  // TASK-280 AC-2: the right cell holds the chip only; the progress line is a block under the row.
  it("an installing model row keeps the chip in the right cell and the progress under the row", async () => {
    const onCancel = vi.fn();
    const event: ModelsProgressEvent = {
      id: "tr",
      receivedBytes: 50,
      totalBytes: 100,
      state: "downloading",
    };
    renderSetup(status({ tr: "installing" }), { progress: { tr: event }, onCancel });
    const row = setupRow("Translation");
    const bar = within(row).getByRole("progressbar");
    const line = bar.closest(".download") as HTMLElement;
    expect(line.parentElement).toBe(row);
    expect(cell(row).contains(line)).toBe(false);
    expect(within(cell(row)).getByText("Installing")).toBeTruthy();
    expect(within(cell(row)).queryByRole("progressbar")).toBeNull();
    expect(within(cell(row)).queryByRole("button")).toBeNull();
    // The licence chip stays in the description, not in the progress block.
    const chip = within(row).getByText("Non-commercial data");
    expect(row.querySelector(".step__desc")?.contains(chip)).toBe(true);
    expect(line.contains(chip)).toBe(false);
    await userEvent.click(
      within(line).getByRole("button", { name: "Cancel download Translation model" }),
    );
    expect(onCancel).toHaveBeenCalledTimes(1);
    expect(onCancel).toHaveBeenCalledWith("tr");
  });

  it("the list alone saying installing, with no event, still puts the line under the row", () => {
    renderSetup(status({ viV: "installing" }));
    const row = setupRow("Vietnamese voices");
    const line = within(row).getByRole("progressbar").closest(".download") as HTMLElement;
    expect(line.parentElement).toBe(row);
    expect(within(cell(row)).getByText("Installing")).toBeTruthy();
  });

  it("a running event shows the Installing chip even when the list still says missing", () => {
    const event: ModelsProgressEvent = {
      id: "enV",
      receivedBytes: 10,
      totalBytes: 100,
      state: "downloading",
    };
    renderSetup(status({ enV: "missing" }), { progress: { enV: event } });
    const row = setupRow("English voices");
    expect(within(cell(row)).getByText("Installing")).toBeTruthy();
    expect(within(row).queryByRole("button", { name: /^Download/ })).toBeNull();
    expect(fixSentences(row)).toEqual(["Wait until the install finishes, then choose Re-check."]);
  });

  it("a missing model row still offers Download in the right cell and no progress line", () => {
    renderSetup(status({ sr: "missing" }));
    const row = setupRow("Speech recognition");
    expect(
      within(cell(row)).getByRole("button", { name: "Download Speech recognition model" }),
    ).toBeTruthy();
    expect(row.querySelector(".download")).toBeNull();
  });
});
