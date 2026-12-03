// @vitest-environment jsdom
import { act, cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { sampleMeetings, sampleModels } from "../ipc/mockTransport";
import { ClockProvider } from "../shared/clock";
import { createManualClock } from "../shared/testing/manualClock";
import { TopBarView, type TopBarViewProps } from "./TopBarView";
import { renderApp, type RenderAppOptions } from "../shared/testing/renderApp";

// M1-51 shell: sidebar (AC-12 to AC-14, AC-32), top bar (AC-15 to AC-19, AC-35, AC-36).
const ready = (options: RenderAppOptions = {}): RenderAppOptions => ({
  models: sampleModels().map((m) => ({ ...m, state: "ok" as const })),
  ...options,
});

const bar = () => within(screen.getByRole("toolbar", { name: "Meeting controls" }));
const mainNav = () => screen.getByRole("navigation", { name: "Main" });
const sidebar = () => mainNav().closest("aside") as HTMLElement;

type User = ReturnType<typeof renderApp>["user"];

async function fillStartDialog(user: User) {
  const dialog = await screen.findByRole("dialog", { name: "Before you start" });
  await user.selectOptions(
    within(dialog).getByRole("combobox", { name: "Meeting app" }),
    "browser",
  );
  await user.click(within(dialog).getByRole("checkbox", { name: "I use headphones" }));
  await user.click(
    within(dialog).getByRole("checkbox", { name: "My meeting app microphone is set to Interlo" }),
  );
  await user.click(within(dialog).getByRole("button", { name: "Start now" }));
}

describe("sidebar (AC-12, AC-32)", () => {
  it("has the brand, a disabled search, five nav entries with icons, the Local-only card and Settings", async () => {
    renderApp(ready());
    await screen.findByText("Everything is ready on this Mac.");
    const aside = sidebar();
    expect(aside.className).toContain("sb");
    expect(aside.querySelector('img[src="/interlo-icon.svg"]')).toBeTruthy();
    expect(within(aside).getByText("Interlo")).toBeTruthy();
    const search = within(aside).getByRole("button", { name: /Search or run a command/ });
    expect((search as HTMLButtonElement).disabled).toBe(true);
    expect(search.textContent).toContain("⌘K");
    const nav = within(mainNav());
    for (const label of ["Home", "Live meeting", "Meetings", "Workspace", "Setup"]) {
      expect(nav.getByRole("button", { name: label }).querySelector("svg")).toBeTruthy();
    }
    expect(within(aside).getByRole("button", { name: "Settings" })).toBeTruthy();
    expect(within(aside).getByText("Local only")).toBeTruthy();
  });

  it("marks the open screen and moves the mark when another entry is pressed", async () => {
    const { user } = renderApp(ready());
    const nav = within(mainNav());
    expect(nav.getByRole("button", { name: "Home" }).getAttribute("aria-current")).toBe("page");
    await user.click(nav.getByRole("button", { name: "Meetings" }));
    expect(nav.getByRole("button", { name: "Meetings" }).getAttribute("aria-current")).toBe("page");
    expect(nav.getByRole("button", { name: "Home" }).hasAttribute("aria-current")).toBe(false);
  });

  it("keeps Meetings marked while a meeting is open", async () => {
    const { user } = renderApp(ready({ screen: "meetings" }));
    await user.click(await screen.findByRole("button", { name: "Weekly planning" }));
    expect(
      within(mainNav()).getByRole("button", { name: "Meetings" }).getAttribute("aria-current"),
    ).toBe("page");
  });

  it("opens the settings sheet", async () => {
    const { user } = renderApp(ready());
    await user.click(within(sidebar()).getByRole("button", { name: "Settings" }));
    expect(await screen.findByRole("dialog")).toBeTruthy();
  });
});

describe("Workspace entry and brand icon (TASK-290 AC-1 to AC-3)", () => {
  it("keeps Workspace fourth, between Meetings and Setup", async () => {
    renderApp(ready());
    await screen.findByText("Everything is ready on this Mac.");
    const nav = within(mainNav());
    const rendered = nav.getAllByRole("button");
    const expected = ["Home", "Live meeting", "Meetings", "Workspace", "Setup"].map((name) =>
      nav.getByRole("button", { name }),
    );
    expect(rendered).toEqual(expected);
    expect(rendered[3].querySelector("svg")).toBeTruthy();
  });

  it("opens the Workspace page and marks only that entry as current", async () => {
    const { user } = renderApp(ready());
    const nav = within(mainNav());
    await user.click(nav.getByRole("button", { name: "Workspace" }));
    expect(await screen.findByRole("heading", { name: "Workspace", level: 1 })).toBeTruthy();
    const current = nav
      .getAllByRole("button")
      .filter((b) => b.getAttribute("aria-current") === "page");
    expect(current).toEqual([nav.getByRole("button", { name: "Workspace" })]);
  });

  it("shows the app icon first in the brand row, 26 px and decorative, then the name", async () => {
    renderApp(ready());
    const brand = sidebar().querySelector(".brand") as HTMLElement;
    const icon = brand.firstElementChild as HTMLImageElement;
    expect(icon.tagName).toBe("IMG");
    expect(icon.getAttribute("src")).toBe("/interlo-icon.svg");
    expect(icon.getAttribute("width")).toBe("26");
    expect(icon.getAttribute("height")).toBe("26");
    expect(icon.getAttribute("alt")).toBe("");
    expect(brand.childNodes).toHaveLength(2);
    expect(brand.lastChild?.textContent).toBe("Interlo");
  });
});

describe("Setup badge and Local-only card (AC-13, AC-14)", () => {
  it("shows how many setup items are not ready, from the setup check", async () => {
    renderApp();
    await screen.findByText("Some setup items are missing.");
    const setup = within(mainNav()).getByRole("button", { name: "Setup" });
    const hint = setup.getAttribute("aria-describedby");
    expect(hint).toBeTruthy();
    expect(document.getElementById(hint ?? "")?.textContent).toMatch(/^Setup items missing: \d+$/);
    expect(setup.querySelector(".chip")?.textContent).toMatch(/^\d+$/);
  });

  it("shows no badge when every item is ready", async () => {
    renderApp(ready());
    await screen.findByText("Everything is ready on this Mac.");
    const setup = within(mainNav()).getByRole("button", { name: "Setup" });
    expect(setup.querySelector(".chip")).toBeNull();
    expect(setup.hasAttribute("aria-describedby")).toBe(false);
  });

  it("shows no badge and says so when the setup check failed", async () => {
    renderApp({ failing: { check_setup: "shell crashed" } });
    await screen.findByText("Could not check setup");
    expect(
      within(mainNav()).getByRole("button", { name: "Setup" }).querySelector(".chip"),
    ).toBeNull();
  });

  it("has a memory meter that is not available and shows no figure", async () => {
    renderApp(ready());
    const meter = await screen.findByRole("meter", { name: "Memory" });
    expect(meter.getAttribute("aria-disabled")).toBe("true");
    expect(meter.hasAttribute("aria-valuenow")).toBe(false);
  });

  // TASK-272 AC-14: the Local-only card names what the meter will show, with no number.
  it("has a Models RAM caption under the meter and no figure", async () => {
    renderApp(ready());
    const meter = await screen.findByRole("meter", { name: "Memory" });
    const caption = within(sidebar()).getByText("Models RAM");
    expect(caption.className).toContain("localcard__ram");
    expect(caption.textContent).toBe("Models RAM");
    expect(meter.compareDocumentPosition(caption) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(meter.hasAttribute("aria-valuenow")).toBe(false);
    expect(within(sidebar()).queryByText(/\d+(?:\.\d+)?\s*\/\s*\d+\s*GB/)).toBeNull();
  });

  it("says Meeting running with the live dot while a meeting runs", async () => {
    const { user, emit } = renderApp(ready());
    await user.click(await bar().findByRole("button", { name: "Start meeting" }));
    await fillStartDialog(user);
    await emit("meeting://status", { state: "running" });
    const card = sidebar().querySelector(".localcard") as HTMLElement;
    expect(await within(card).findByText("Meeting running")).toBeTruthy();
    expect(card.querySelector(".dot--live")).toBeTruthy();
    // TASK-280: the wireframe running sub-line.
    expect(within(card).getByText("Audio stays on this Mac. Network blocked.")).toBeTruthy();
  });
});

const navButton = (name: string) => within(mainNav()).getByRole("button", { name });
const hintOf = (button: HTMLElement) =>
  document.getElementById(button.getAttribute("aria-describedby") ?? "")?.textContent;

/** Starts a meeting, then returns the way to stop it through the Stop button of the top bar. */
async function runAndStop(user: User, emit: ReturnType<typeof renderApp>["emit"]) {
  await user.click(await bar().findByRole("button", { name: "Start meeting" }));
  await fillStartDialog(user);
  await emit("meeting://status", { state: "running" });
  return async () => {
    await user.click(bar().getByRole("button", { name: "Stop" }));
  };
}

// TASK-280 AC-4: the Live item shows a dot while a meeting runs.
describe("Live item chip (TASK-280 AC-4)", () => {
  it("has no chip and no description while no meeting runs", async () => {
    renderApp(ready());
    await screen.findByText("Everything is ready on this Mac.");
    const live = navButton("Live meeting");
    expect(live.querySelector(".chip")).toBeNull();
    expect(live.hasAttribute("aria-describedby")).toBe(false);
  });

  it("shows a live chip with a hidden dot and the hidden text Meeting running while it runs", async () => {
    const { user, emit } = renderApp(ready());
    await runAndStop(user, emit);
    const live = await waitFor(() => {
      const b = navButton("Live meeting");
      expect(b.querySelector(".chip")).toBeTruthy();
      return b;
    });
    const chip = live.querySelector(".chip") as HTMLElement;
    expect(chip.className).toContain("chip--live");
    expect(chip.getAttribute("aria-hidden")).toBe("true");
    expect(chip.querySelector(".dot--live")).toBeTruthy();
    expect(chip.textContent).toBe("");
    expect(hintOf(live)).toBe("Meeting running");
  });

  it("takes the chip away when the meeting stops", async () => {
    const { user, emit } = renderApp(ready());
    const stop = await runAndStop(user, emit);
    await waitFor(() => expect(navButton("Live meeting").querySelector(".chip")).toBeTruthy());
    await stop();
    await waitFor(() => expect(navButton("Live meeting").querySelector(".chip")).toBeNull());
  });
});

// TASK-280 AC-5 and AC-6: the Meetings item shows how many meetings the list has.
describe("Meetings item count (TASK-280 AC-5, AC-6)", () => {
  const one = sampleMeetings().slice(0, 1);

  it("shows the number of meetings with a hidden text", async () => {
    renderApp(ready());
    await waitFor(() => expect(navButton("Meetings").querySelector(".chip")).toBeTruthy());
    const meetings = navButton("Meetings");
    const chip = meetings.querySelector(".chip") as HTMLElement;
    expect(chip.textContent).toBe("4");
    expect(chip.getAttribute("aria-hidden")).toBe("true");
    expect(hintOf(meetings)).toBe("4 meetings");
  });

  it("says 1 meeting for one meeting", async () => {
    renderApp(ready({ meetings: one }));
    await waitFor(() => expect(navButton("Meetings").querySelector(".chip")).toBeTruthy());
    expect(navButton("Meetings").querySelector(".chip")?.textContent).toBe("1");
    expect(hintOf(navButton("Meetings"))).toBe("1 meeting");
  });

  it("shows no chip while the first read loads", async () => {
    renderApp(ready());
    expect(navButton("Meetings").querySelector(".chip")).toBeNull();
    await waitFor(() => expect(navButton("Meetings").querySelector(".chip")).toBeTruthy());
  });

  it("shows no chip and no error at 0 meetings", async () => {
    renderApp(ready({ meetings: [], screen: "setup" }));
    await screen.findByText("Everything is ready on this Mac.");
    expect(navButton("Meetings").querySelector(".chip")).toBeNull();
    expect(navButton("Meetings").hasAttribute("aria-describedby")).toBe(false);
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("shows no chip and no error when the list command fails", async () => {
    const { transport } = renderApp(
      ready({ failing: { list_meetings: "NOT_IMPLEMENTED" }, screen: "setup" }),
    );
    await screen.findByText("Everything is ready on this Mac.");
    await waitFor(() => expect(transport.rejected).toContain("list_meetings"));
    await act(async () => {});
    expect(navButton("Meetings").querySelector(".chip")).toBeNull();
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("reads the list again after a meeting stops and shows the new number", async () => {
    const { user, emit } = renderApp(ready({ screen: "setup" }));
    await waitFor(() =>
      expect(navButton("Meetings").querySelector(".chip")?.textContent).toBe("4"),
    );
    const stop = await runAndStop(user, emit);
    // While the meeting runs the chip keeps the number it had.
    expect(navButton("Meetings").querySelector(".chip")?.textContent).toBe("4");
    await stop();
    await waitFor(() =>
      expect(navButton("Meetings").querySelector(".chip")?.textContent).toBe("5"),
    );
    expect(hintOf(navButton("Meetings"))).toBe("5 meetings");
  });

  it("reads the list again once per stop, never at a start and never once per second", async () => {
    const clock = createManualClock(Date.UTC(2026, 10, 16, 9, 0, 0));
    const { user, emit, transport } = renderApp(ready({ screen: "setup", clock }));
    const spy = vi.spyOn(transport, "invoke");
    const reads = () => spy.mock.calls.filter(([cmd]) => cmd === "list_meetings").length;
    await waitFor(() => expect(navButton("Meetings").querySelector(".chip")).toBeTruthy());
    const before = reads();
    const stop = await runAndStop(user, emit);
    expect(reads()).toBe(before);
    for (let i = 0; i < 30; i++) act(() => clock.advance(1000));
    expect(reads()).toBe(before);
    await stop();
    await waitFor(() => expect(reads()).toBe(before + 1));
  });

  it("keeps the old number and shows no error when the read after a stop fails", async () => {
    const { user, emit, transport } = renderApp(ready({ screen: "setup" }));
    await waitFor(() =>
      expect(navButton("Meetings").querySelector(".chip")?.textContent).toBe("4"),
    );
    const stop = await runAndStop(user, emit);
    transport.failCommand("list_meetings", "shell crashed");
    await stop();
    await waitFor(() => expect(transport.rejected).toContain("list_meetings"));
    await act(async () => {});
    expect(navButton("Meetings").querySelector(".chip")?.textContent).toBe("4");
    expect(screen.queryByRole("alert")).toBeNull();
  });

  /** Holds every later list read until the test releases it. */
  function holdListReads(transport: ReturnType<typeof renderApp>["transport"]) {
    const real = transport.invoke;
    const held: Array<() => Promise<void>> = [];
    vi.spyOn(transport, "invoke").mockImplementation(
      <T,>(cmd: string, args?: Record<string, unknown>) => {
        if (cmd !== "list_meetings") return real<T>(cmd, args);
        const answer = real<T>(cmd, args);
        return new Promise<T>((resolve) => {
          held.push(() => act(async () => resolve(await answer)));
        });
      },
    );
    return held;
  }

  const countText = () => navButton("Meetings").querySelector(".chip")?.textContent;

  it("keeps a read that is still pending when the next meeting starts", async () => {
    const { user, emit, transport } = renderApp(ready({ screen: "setup" }));
    await waitFor(() => expect(countText()).toBe("4"));
    const held = holdListReads(transport);
    const stop = await runAndStop(user, emit);
    await stop();
    await waitFor(() => expect(held).toHaveLength(1));
    await emit("meeting://status", { state: "idle" });
    await runAndStop(user, emit);
    await held[0]?.();
    expect(countText()).toBe("5");
  });

  it("ignores an older read that answers after a newer one", async () => {
    const { user, emit, transport } = renderApp(ready({ screen: "setup" }));
    await waitFor(() => expect(countText()).toBe("4"));
    const held = holdListReads(transport);
    for (const reads of [1, 2]) {
      const stop = await runAndStop(user, emit);
      await stop();
      await waitFor(() => expect(held).toHaveLength(reads));
      await emit("meeting://status", { state: "idle" });
    }
    await held[1]?.();
    expect(countText()).toBe("6");
    await held[0]?.();
    expect(countText()).toBe("6");
  });
});

describe("top bar, idle (AC-15)", () => {
  it("shows the language pair, a disabled swap, Start and the compact window link", async () => {
    renderApp(ready());
    const inBar = bar();
    expect(inBar.getByText("SPEAKS")).toBeTruthy();
    expect(inBar.getByText("HEARS")).toBeTruthy();
    expect(inBar.getByText("Vietnamese")).toBeTruthy();
    expect(inBar.getByText("English")).toBeTruthy();
    const swap = inBar.getByRole("button", { name: "Swap languages" }) as HTMLButtonElement;
    expect(swap.disabled).toBe(true);
    const pair = inBar.getByRole("button", { name: /^Language pair/ }) as HTMLButtonElement;
    expect(pair.disabled).toBe(true);
    expect(inBar.getByRole("button", { name: "Start meeting" })).toBeTruthy();
    expect(inBar.getByRole("link", { name: "Compact window" }).getAttribute("href")).toBe(
      "#surface=compact-panel",
    );
  });

  // TASK-272 AC-13: the theme button of the wireframe is drawn, disabled.
  it("has a disabled theme button with the sliders icon after the compact window link", async () => {
    renderApp(ready());
    const inBar = bar();
    const theme = inBar.getByRole("button", { name: "Switch light or dark" }) as HTMLButtonElement;
    expect(theme.disabled).toBe(true);
    expect(theme.className).toContain("iconbtn");
    expect(theme.title).toBe("Not available yet");
    const hint = document.getElementById(theme.getAttribute("aria-describedby") as string);
    expect(hint?.textContent).toBe("Not available yet");
    const svg = theme.querySelector("svg");
    expect(svg?.getAttribute("width")).toBe("17");
    const compact = inBar.getByRole("link", { name: "Compact window" });
    expect(compact.compareDocumentPosition(theme) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  });
});

describe("Start from the top bar (AC-16, AC-17, AC-18, AC-35)", () => {
  it("opens the dialog on any screen, returns focus on Cancel, and confirms into Live", async () => {
    const { user } = renderApp(ready({ screen: "meetings" }));
    const start = await bar().findByRole("button", { name: "Start meeting" });
    await user.click(start);
    const dialog = await screen.findByRole("dialog", { name: "Before you start" });
    const mode = within(dialog).getByRole("combobox", { name: "Mode" }) as HTMLSelectElement;
    expect(mode.value).toBe("both");
    await user.click(within(dialog).getByRole("button", { name: "Cancel" }));
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(document.activeElement).toBe(start);

    await user.click(start);
    await fillStartDialog(user);
    expect(await screen.findByRole("heading", { name: "Live meeting", level: 1 })).toBeTruthy();
  });

  it("lists the start modes in the menu and opens the dialog with the chosen mode", async () => {
    const { user } = renderApp(ready());
    await user.click(await bar().findByRole("button", { name: "More start options" }));
    const items = screen.getAllByRole("menuitem").map((i) => i.textContent);
    expect(items).toEqual(["Both directionsdefault", "Listen only", "Speak only", "Review setup"]);
    await user.click(screen.getByRole("menuitem", { name: "Listen only" }));
    const dialog = await screen.findByRole("dialog", { name: "Before you start" });
    const mode = within(dialog).getByRole("combobox", { name: "Mode" }) as HTMLSelectElement;
    expect(mode.value).toBe("listen");
  });

  it("moves with the arrow keys and closes on Escape, returning focus to the menu button", async () => {
    const { user } = renderApp(ready());
    const toggle = await bar().findByRole("button", { name: "More start options" });
    await user.click(toggle);
    expect(document.activeElement).toBe(screen.getByRole("menuitem", { name: /Both directions/ }));
    await user.keyboard("{ArrowDown}");
    expect(document.activeElement).toBe(screen.getByRole("menuitem", { name: "Listen only" }));
    await user.keyboard("{Escape}");
    expect(screen.queryByRole("menu")).toBeNull();
    expect(document.activeElement).toBe(toggle);
  });

  it("opens Setup from Review setup", async () => {
    const { user } = renderApp(ready());
    await user.click(await bar().findByRole("button", { name: "More start options" }));
    await user.click(screen.getByRole("menuitem", { name: "Review setup" }));
    expect(await screen.findByRole("heading", { name: "Set up Interlo", level: 1 })).toBeTruthy();
  });

  it("opens Setup with a toast naming what is not on, and no dialog, when setup is not ready", async () => {
    const { user } = renderApp({ devices: { vmic: "missing" } });
    await screen.findByText("Some setup items are missing.");
    await user.click(bar().getByRole("button", { name: "Start meeting" }));
    expect(await screen.findByRole("heading", { name: "Set up Interlo", level: 1 })).toBeTruthy();
    expect(screen.getByText(/^Finish setup first\. Not turned on yet: .+\.$/)).toBeTruthy();
    expect(screen.queryByRole("dialog")).toBeNull();
    const start = bar().getByRole("button", { name: "Start meeting" }) as HTMLButtonElement;
    expect(start.disabled).toBe(false);
  });

  it("checks setup again when the first check failed, then opens the dialog", async () => {
    const { user, transport } = renderApp(ready({ failing: { check_setup: "shell crashed" } }));
    await screen.findByText("Could not check setup");
    transport.heal("check_setup");
    await user.click(bar().getByRole("button", { name: "Start meeting" }));
    expect(await screen.findByRole("dialog", { name: "Before you start" })).toBeTruthy();
  });

  it("shows an error toast and opens nothing when the check fails again", async () => {
    const { user } = renderApp(ready({ failing: { check_setup: "shell crashed" } }));
    await screen.findByText("Could not check setup");
    await user.click(bar().getByRole("button", { name: "Start meeting" }));
    expect(await screen.findByText(/^Could not check setup: /)).toBeTruthy();
    expect(screen.queryByRole("dialog")).toBeNull();
  });
});

describe("top bar, meeting running (AC-19, AC-36)", () => {
  async function runMeeting(options: RenderAppOptions = {}) {
    const app = renderApp(ready(options));
    await app.user.click(await bar().findByRole("button", { name: "Start meeting" }));
    await fillStartDialog(app.user);
    await app.emit("meeting://status", { state: "running" });
    await within(sidebar().querySelector(".localcard") as HTMLElement).findByText(
      "Meeting running",
    );
    return app;
  }

  it("shows the Live chip and a Stop button instead of Start", async () => {
    await runMeeting();
    expect(bar().getByRole("button", { name: "Live" })).toBeTruthy();
    expect(bar().queryByRole("button", { name: "Start meeting" })).toBeNull();
    expect(bar().getByRole("button", { name: "Stop" })).toBeTruthy();
  });

  it("returns to the idle top bar after Stop", async () => {
    const { user } = await runMeeting();
    await user.click(bar().getByRole("button", { name: "Stop" }));
    expect(await bar().findByRole("button", { name: "Start meeting" })).toBeTruthy();
  });

  it("keeps the Live chip and shows an error banner with Retry when stop fails", async () => {
    const { user, transport } = await runMeeting();
    transport.failCommand("stop_meeting", "shell crashed");
    await user.click(bar().getByRole("button", { name: "Stop" }));
    const alert = await screen.findByRole("alert");
    expect(within(alert).getByRole("button", { name: "Retry" })).toBeTruthy();
    expect(bar().getByText("Live")).toBeTruthy();
    const stop = bar().getByRole("button", { name: "Stop" }) as HTMLButtonElement;
    expect(stop.disabled).toBe(false);
    transport.heal("stop_meeting");
    await user.click(within(alert).getByRole("button", { name: "Retry" }));
    expect(await bar().findByRole("button", { name: "Start meeting" })).toBeTruthy();
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("goes back to idle with no banner when the shell says there is no meeting", async () => {
    const { user, transport } = await runMeeting();
    transport.failCommand("stop_meeting", {
      code: "NO_MEETING",
      message: "No meeting is running.",
    });
    await user.click(bar().getByRole("button", { name: "Stop" }));
    expect(await bar().findByRole("button", { name: "Start meeting" })).toBeTruthy();
    expect(screen.queryByRole("alert")).toBeNull();
  });
});

// TASK-280 AC-7: the Live chip counts the time of the meeting.
describe("Live chip clock (TASK-280 AC-7)", () => {
  const START = Date.UTC(2026, 10, 16, 9, 0, 0);
  const live = () => bar().getByRole("button", { name: "Live" });

  it("reads Live and the elapsed time from the start, every second, with the digits hidden", async () => {
    const clock = createManualClock(START);
    const { user, emit } = renderApp(ready({ clock }));
    await runAndStop(user, emit);
    expect(live().textContent).toBe("Live · 00:00:00");
    act(() => clock.advance(5000));
    expect(live().textContent).toBe("Live · 00:00:05");
    act(() => clock.advance(3_600_000));
    expect(live().textContent).toBe("Live · 01:00:05");
    // The digits are hidden, so the name stays "Live" and nothing is announced each second.
    expect(live().querySelector(".topbar__clock")?.getAttribute("aria-hidden")).toBe("true");
    expect(live().textContent).not.toMatch(/paused/i);
  });

  it("adds paused while the meeting is paused, keeps counting, and takes it away on resume", async () => {
    const clock = createManualClock(START);
    const { user, emit } = renderApp(ready({ clock }));
    await runAndStop(user, emit);
    await user.click(await screen.findByRole("button", { name: "Pause" }));
    // jsdom puts no space between the parts of the name; a browser does, for flex items.
    const paused = await bar().findByRole("button", { name: /^Live ?paused$/ });
    expect(paused.textContent).toBe("Live · 00:00:00 · paused");
    act(() => clock.advance(5000));
    expect(paused.textContent).toBe("Live · 00:00:05 · paused");
    await user.click(screen.getByRole("button", { name: "Resume" }));
    expect((await bar().findByRole("button", { name: "Live" })).textContent).toBe(
      "Live · 00:00:05",
    );
  });

  it("does not say paused when only one direction is muted", async () => {
    const { user, emit } = renderApp(ready({ clock: createManualClock(START) }));
    await runAndStop(user, emit);
    await user.click(await screen.findByRole("button", { name: "Mute my voice" }));
    expect(await screen.findByRole("button", { name: "Unmute my voice" })).toBeTruthy();
    expect(live().textContent).toBe("Live · 00:00:00");
  });

  it("releases the clock when the meeting stops", async () => {
    const clock = createManualClock(START);
    const { user, emit } = renderApp(ready({ clock, screen: "setup" }));
    await waitFor(() => expect(navButton("Meetings").querySelector(".chip")).toBeTruthy());
    const idle = clock.subscribers();
    const stop = await runAndStop(user, emit);
    await waitFor(() => expect(clock.subscribers()).toBeGreaterThan(idle));
    await stop();
    await bar().findByRole("button", { name: "Start meeting" });
    expect(clock.subscribers()).toBe(idle);
  });

  const view = (clock: ReturnType<typeof createManualClock>, over: Partial<TopBarViewProps>) =>
    render(
      <ClockProvider clock={clock}>
        <TopBarView
          running
          stopping={false}
          starting={false}
          startedAtMs={START}
          paused={false}
          backToMeetings={false}
          onStart={() => {}}
          onReviewSetup={() => {}}
          onStop={() => {}}
          onGoLive={() => {}}
          onBack={() => {}}
          {...over}
        />
      </ClockProvider>,
    );

  it("reads Live alone and keeps no clock while the meeting has no start time", () => {
    const clock = createManualClock(START);
    view(clock, { startedAtMs: null });
    expect(screen.getByRole("button", { name: "Live" }).textContent).toBe("Live");
    expect(clock.subscribers()).toBe(0);
    cleanup();
  });

  it("reads 00:00:00 when the start time is ahead of the clock", () => {
    const clock = createManualClock(START);
    view(clock, { startedAtMs: START + 5000 });
    expect(screen.getByRole("button", { name: "Live" }).textContent).toBe("Live · 00:00:00");
    cleanup();
  });

  it("lets the hours grow past two digits", () => {
    const clock = createManualClock(START);
    view(clock, { startedAtMs: START - 360_000 * 1000 });
    expect(screen.getByRole("button", { name: "Live" }).textContent).toBe("Live · 100:00:00");
    cleanup();
  });

  it("still opens the Live screen when pressed", async () => {
    const clock = createManualClock(START);
    const onGoLive = vi.fn();
    view(clock, { onGoLive });
    await userEvent.click(screen.getByRole("button", { name: "Live" }));
    expect(onGoLive).toHaveBeenCalledTimes(1);
    cleanup();
  });
});

// TASK-280 AC-8: the back chip is on the meeting detail page only.
describe("Back chip (TASK-280 AC-8)", () => {
  const back = () => bar().queryByRole("button", { name: "Back to Meetings" });

  it("shows on the meeting detail page before the language pair, and opens Meetings", async () => {
    const { user } = renderApp(ready({ screen: "meetings" }));
    await user.click(await screen.findByRole("button", { name: "Weekly planning" }));
    const chip = (await bar().findByRole("button", {
      name: "Back to Meetings",
    })) as HTMLButtonElement;
    expect(chip.className).toContain("chip");
    expect(chip.querySelector("svg")?.getAttribute("aria-hidden")).toBe("true");
    expect(chip.textContent).toBe("Meetings");
    const pair = bar().getByRole("button", { name: "Language pair" });
    expect(chip.compareDocumentPosition(pair) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    // Tab reaches it first: it is the first button of the toolbar.
    expect(bar().getAllByRole("button")[0]).toBe(chip);
    await user.click(chip);
    expect(await screen.findByRole("heading", { name: "Meetings", level: 1 })).toBeTruthy();
    expect(back()).toBeNull();
    expect(
      within(mainNav()).getByRole("button", { name: "Meetings" }).getAttribute("aria-current"),
    ).toBe("page");
  });

  it.each(["home", "live", "meetings", "workspace", "setup"] as const)(
    "is absent on the %s screen",
    async (screenId) => {
      renderApp(ready({ screen: screenId }));
      await bar().findByRole("button", { name: "Language pair" });
      expect(back()).toBeNull();
    },
  );
});

describe("Setup badge follows the Setup screen (AC-13)", () => {
  it("drops the badge once the missing model is downloaded on Setup", async () => {
    const { user } = renderApp({ screen: "setup" });
    const setup = () => within(mainNav()).getByRole("button", { name: "Setup" });
    await screen.findByText("Some setup items are missing.");
    expect(setup().querySelector(".chip")).toBeTruthy();
    await user.click(await screen.findByRole("button", { name: /^Download / }));
    const dialog = await screen.findByRole("dialog", { name: /^Download / });
    await user.click(within(dialog).getByRole("checkbox", { name: "I accept this licence" }));
    await user.click(within(dialog).getByRole("button", { name: "Download" }));
    await screen.findByText("Everything is ready on this Mac.", {}, { timeout: 4000 });
    expect(setup().querySelector(".chip")).toBeNull();
  });
});

describe("Setup badge after a download in Settings (AC-13)", () => {
  it("drops the badge when a model download finishes while another screen is open", async () => {
    const { user, emit } = renderApp();
    const setup = () => within(mainNav()).getByRole("button", { name: "Setup" });
    await screen.findByText("Some setup items are missing.");
    expect(setup().querySelector(".chip")).toBeTruthy();

    await user.click(within(sidebar()).getByRole("button", { name: "Settings" }));
    const sheet = await screen.findByRole("dialog", { name: "Settings" });
    await user.click(within(sheet).getByRole("tab", { name: "Models" }));
    await user.click(within(sheet).getByRole("button", { name: "Download English voice" }));
    const licence = await screen.findByRole("dialog", { name: "Download English voice" });
    await user.click(within(licence).getByRole("checkbox", { name: "I accept this licence" }));
    await user.click(within(licence).getByRole("button", { name: "Download" }));
    // The shell tells the UI that the download finished.
    await emit("models://progress", { id: "enV", receivedBytes: 1, totalBytes: 1, state: "ok" });
    await user.click(within(sheet).getByRole("button", { name: "Close settings" }));

    await screen.findByText("Everything is ready on this Mac.", {}, { timeout: 4000 });
    expect(setup().querySelector(".chip")).toBeNull();
  });
});
