// @vitest-environment jsdom
import { act, screen, within } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { sampleModels, type MockTransport } from "../../ipc/mockTransport";
import type { SetupStatus } from "../../ipc/types";
import { createManualClock } from "../../shared/testing/manualClock";
import { ensureChecked } from "../../shared/testing/flows";
import { renderApp, type RenderAppOptions } from "../../shared/testing/renderApp";

const readyModels = () => sampleModels().map((m) => ({ ...m, state: "ok" as const }));
const ready = (options: RenderAppOptions = {}): RenderAppOptions => ({
  models: readyModels(),
  ...options,
});
/** No headphones on the default output: the owner has to confirm them by hand. */
const noPhones = (): RenderAppOptions => ready({ devices: { phones: "missing" } });

const PANEL = "Before you start";
const HEADPHONES = "I use headphones";
const MEETING_MIC = "My meeting app microphone is set to Interlo";

/** The Start button of the Live screen itself. The top bar has one with the same name. */
const liveStart = () =>
  within(screen.getByRole("main")).findByRole("button", { name: "Start meeting" });
/** The Start button of the top bar. */
const topBarStart = () =>
  within(screen.getByRole("toolbar", { name: "Meeting controls" })).findByRole("button", {
    name: "Start meeting",
  });

function startCalls(invoke: { mock: { calls: unknown[][] } }) {
  return invoke.mock.calls.filter(([cmd]) => cmd === "start_meeting").map(([, args]) => args);
}

async function openPanelOnLive(options: RenderAppOptions = {}) {
  const app = renderApp({ screen: "live", ...options });
  await app.user.click(await liveStart());
  const panel = await screen.findByRole("region", { name: PANEL });
  return { ...app, panel };
}

describe("Before you start panel on Live", () => {
  it("opens when Start is pressed, with a meeting app list and two confirmations", async () => {
    const { panel } = await openPanelOnLive(noPhones());

    const select = within(panel).getByRole("combobox", { name: "Meeting app" });
    const options = within(select)
      .getAllByRole("option")
      .map((o) => (o as HTMLOptionElement).textContent);
    expect(options).toEqual([
      "Choose a meeting app",
      "Meeting app in the browser",
      "Meeting app (desktop)",
    ]);
    expect(
      (within(panel).getByRole("checkbox", { name: HEADPHONES }) as HTMLInputElement).checked,
    ).toBe(false);
    expect(
      (within(panel).getByRole("checkbox", { name: MEETING_MIC }) as HTMLInputElement).checked,
    ).toBe(false);
  });

  it("does not start the meeting until the panel is confirmed", async () => {
    const { transport } = await openPanelOnLive(ready());
    const invoke = vi.spyOn(transport, "invoke");
    expect(startCalls(invoke)).toEqual([]);
    expect(screen.queryByText("Starting meeting…")).toBeNull();
  });

  it("sends the chosen mode, meeting app id and both confirmations", async () => {
    const { user, panel, transport } = await openPanelOnLive(ready());
    const invoke = vi.spyOn(transport, "invoke");

    await user.selectOptions(screen.getByRole("combobox", { name: "Mode" }), "listen");
    await user.selectOptions(
      within(panel).getByRole("combobox", { name: "Meeting app" }),
      "desktop",
    );
    await ensureChecked(user, panel, HEADPHONES);
    await ensureChecked(user, panel, MEETING_MIC);
    await user.click(within(panel).getByRole("button", { name: "Start now" }));

    await screen.findByText("Starting meeting…");
    expect(startCalls(invoke)).toEqual([
      {
        mode: "listen",
        meetingAppId: "desktop",
        checks: { headphonesConfirmed: true, meetingMicConfirmed: true },
      },
    ]);
  });

  it("keeps the mode switch outside the panel and Cancel closes the panel", async () => {
    const { user, panel } = await openPanelOnLive(ready());
    expect(within(panel).queryByRole("combobox", { name: "Mode" })).toBeNull();
    expect(screen.getByRole("combobox", { name: "Mode" })).toBeTruthy();

    await user.click(within(panel).getByRole("button", { name: "Cancel" }));
    expect(screen.queryByRole("region", { name: PANEL })).toBeNull();
    expect(await liveStart()).toBeTruthy();
  });

  it("START_CHECK_FAILED shows the failed checks as fix steps and keeps the panel and choices", async () => {
    const { user, panel } = await openPanelOnLive(noPhones());
    await user.click(within(panel).getByRole("checkbox", { name: MEETING_MIC }));
    await user.click(within(panel).getByRole("button", { name: "Start now" }));

    const alert = await screen.findByRole("alert");
    expect(
      within(alert).getByText("Confirm before starting: headphones in use, meeting app chosen."),
    ).toBeTruthy();
    const steps = within(alert)
      .getAllByRole("listitem")
      .map((li) => li.textContent);
    expect(steps).toHaveLength(2);
    expect(steps[0]).toBe(
      'Choose headphones as the sound output of your Mac, then tick "I use headphones".',
    );
    expect(steps[1]).toContain("Choose your meeting app");

    // The panel stays open and keeps what the owner already confirmed.
    const again = screen.getByRole("region", { name: PANEL });
    expect(
      (within(again).getByRole("checkbox", { name: MEETING_MIC }) as HTMLInputElement).checked,
    ).toBe(true);
    expect(screen.queryByText("Meeting running.")).toBeNull();
  });

  it("starts once the owner has done the fix steps", async () => {
    const { user, panel } = await openPanelOnLive(noPhones());
    await user.click(within(panel).getByRole("button", { name: "Start now" }));
    await screen.findByRole("alert");

    const again = screen.getByRole("region", { name: PANEL });
    await user.click(within(again).getByRole("checkbox", { name: HEADPHONES }));
    await user.click(within(again).getByRole("checkbox", { name: MEETING_MIC }));
    await user.selectOptions(
      within(again).getByRole("combobox", { name: "Meeting app" }),
      "browser",
    );
    await user.click(within(again).getByRole("button", { name: "Start now" }));

    await screen.findByText("Starting meeting…");
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("SETUP_INCOMPLETE keeps working: the message and Open Setup, and the panel closes", async () => {
    const { user, panel } = await openPanelOnLive();
    await user.click(within(panel).getByRole("button", { name: "Start now" }));

    expect(await screen.findByText("Finish setup first. Not turned on yet: Models.")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Open Setup" })).toBeTruthy();
    expect(screen.queryByRole("region", { name: PANEL })).toBeNull();
  });
});

describe("Before you start dialog from Home and the top bar", () => {
  it("opens from the top bar with its own mode choice, and a started meeting opens Live", async () => {
    const { user, transport } = renderApp({ screen: "home", ...ready() });
    const invoke = vi.spyOn(transport, "invoke");
    await user.click(await topBarStart());

    const panel = await screen.findByRole("dialog", { name: PANEL });
    await user.selectOptions(within(panel).getByRole("combobox", { name: "Mode" }), "speak");
    await user.selectOptions(
      within(panel).getByRole("combobox", { name: "Meeting app" }),
      "browser",
    );
    await ensureChecked(user, panel, HEADPHONES);
    await ensureChecked(user, panel, MEETING_MIC);
    await user.click(within(panel).getByRole("button", { name: "Start now" }));

    expect(await screen.findByRole("heading", { name: "Live meeting" })).toBeTruthy();
    expect(startCalls(invoke)).toEqual([
      {
        mode: "speak",
        meetingAppId: "browser",
        checks: { headphonesConfirmed: true, meetingMicConfirmed: true },
      },
    ]);
  });

  it("opens from Today's meetings with the same dialog", async () => {
    const { user } = renderApp({ screen: "home", ...ready() });
    const card = await screen.findByRole("region", { name: "Today's meetings" });
    await user.click(within(card).getByRole("button", { name: "Start meeting" }));
    expect(await screen.findByRole("dialog", { name: PANEL })).toBeTruthy();
  });

  it("shows START_CHECK_FAILED inside the dialog and stays on Home", async () => {
    const { user } = renderApp({ screen: "home", ...noPhones() });
    await user.click(await topBarStart());
    const panel = await screen.findByRole("dialog", { name: PANEL });
    await user.click(within(panel).getByRole("button", { name: "Start now" }));

    const alert = await within(panel).findByRole("alert");
    expect(within(alert).getAllByRole("listitem")).toHaveLength(3);
    expect(screen.getByRole("heading", { name: "Today", level: 1 })).toBeTruthy();
    expect(screen.getByRole("dialog", { name: PANEL })).toBeTruthy();
  });

  it("forgets a refused start when the dialog is cancelled", async () => {
    const { user } = renderApp({ screen: "home", ...ready() });
    await user.click(await topBarStart());
    const panel = await screen.findByRole("dialog", { name: PANEL });
    await user.click(within(panel).getByRole("button", { name: "Start now" }));
    await within(panel).findByRole("alert");
    await user.click(within(panel).getByRole("button", { name: "Cancel" }));

    await user.click(await topBarStart());
    const again = await screen.findByRole("dialog", { name: PANEL });
    expect(within(again).queryByRole("alert")).toBeNull();
  });

  it("opens Setup with a toast instead of a dialog while setup is not ready", async () => {
    const { user } = renderApp({ screen: "home" });
    await screen.findByText("Some setup items are missing.");
    await user.click(await topBarStart());
    expect(await screen.findByRole("heading", { name: "Set up Interlo", level: 1 })).toBeTruthy();
    expect(screen.queryByRole("dialog", { name: PANEL })).toBeNull();
  });
});

describe("10-minute reminder on Live", () => {
  const REMINDER = "Check that your meeting app microphone is still set to Interlo.";
  const TEN_MINUTES = 600_000;

  async function runMeeting() {
    const clock = createManualClock(Date.UTC(2026, 10, 17, 9, 0, 0));
    const app = renderApp({ screen: "live", clock, ...ready() });
    await app.user.click(await liveStart());
    const panel = await screen.findByRole("region", { name: PANEL });
    await app.user.selectOptions(
      within(panel).getByRole("combobox", { name: "Meeting app" }),
      "browser",
    );
    await ensureChecked(app.user, panel, HEADPHONES);
    await ensureChecked(app.user, panel, MEETING_MIC);
    await app.user.click(within(panel).getByRole("button", { name: "Start now" }));
    await screen.findByText("Starting meeting…");
    await app.emit("meeting://status", { state: "running" });
    await screen.findByText("Meeting running.");
    return { ...app, clock };
  }

  it("appears after 10 minutes of running, not one millisecond before", async () => {
    const { clock } = await runMeeting();
    expect(screen.queryByText(REMINDER)).toBeNull();

    act(() => clock.advance(TEN_MINUTES - 1));
    expect(screen.queryByText(REMINDER)).toBeNull();

    act(() => clock.advance(1));
    expect(screen.getByText(REMINDER)).toBeTruthy();
  });

  it("can be dismissed and comes back at the next 10-minute mark", async () => {
    const { user, clock } = await runMeeting();
    act(() => clock.advance(TEN_MINUTES));
    await user.click(screen.getByRole("button", { name: "Dismiss reminder" }));
    expect(screen.queryByText(REMINDER)).toBeNull();

    act(() => clock.advance(TEN_MINUTES - 1));
    expect(screen.queryByText(REMINDER)).toBeNull();
    act(() => clock.advance(1));
    expect(screen.getByText(REMINDER)).toBeTruthy();
  });

  it("goes away when the meeting stops", async () => {
    const { user, clock } = await runMeeting();
    act(() => clock.advance(TEN_MINUTES));
    expect(screen.getByText(REMINDER)).toBeTruthy();

    await user.click(screen.getByRole("button", { name: "Stop meeting" }));
    await liveStart();
    expect(screen.queryByText(REMINDER)).toBeNull();
  });
});

describe("Headphones answer is pre-filled from the detected output", () => {
  const checked = (panel: HTMLElement, name: string) =>
    (within(panel).getByRole("checkbox", { name }) as HTMLInputElement).checked;

  it("ticks headphones when the setup report finds headphones, and never ticks the meeting microphone", async () => {
    const { panel } = await openPanelOnLive(ready({ devices: { phones: "ok" } }));
    expect(checked(panel, HEADPHONES)).toBe(true);
    expect(checked(panel, MEETING_MIC)).toBe(false);
  });

  it("leaves headphones unticked when no headphones are detected", async () => {
    const { panel } = await openPanelOnLive(ready({ devices: { phones: "missing" } }));
    expect(checked(panel, HEADPHONES)).toBe(false);
    expect(checked(panel, MEETING_MIC)).toBe(false);
  });

  it("fills the answer again at every Start, even after the owner cleared it", async () => {
    const { user, panel } = await openPanelOnLive(ready({ devices: { phones: "ok" } }));
    await user.click(within(panel).getByRole("checkbox", { name: HEADPHONES }));
    expect(checked(panel, HEADPHONES)).toBe(false);
    await user.click(within(panel).getByRole("button", { name: "Cancel" }));

    await user.click(await liveStart());
    const again = await screen.findByRole("region", { name: PANEL });
    expect(checked(again, HEADPHONES)).toBe(true);
  });

  it("sends the pre-filled headphones answer without a click", async () => {
    const { user, panel, transport } = await openPanelOnLive(ready({ devices: { phones: "ok" } }));
    const invoke = vi.spyOn(transport, "invoke");
    await user.selectOptions(
      within(panel).getByRole("combobox", { name: "Meeting app" }),
      "browser",
    );
    await user.click(within(panel).getByRole("checkbox", { name: MEETING_MIC }));
    await user.click(within(panel).getByRole("button", { name: "Start now" }));

    await screen.findByText("Starting meeting…");
    expect(startCalls(invoke)).toEqual([
      {
        mode: "both",
        meetingAppId: "browser",
        checks: { headphonesConfirmed: true, meetingMicConfirmed: true },
      },
    ]);
  });
});

describe("Headphones answer is pre-filled in the dialog from Home and the top bar", () => {
  const dialogCheckbox = (dialog: HTMLElement, name: string) =>
    (within(dialog).getByRole("checkbox", { name }) as HTMLInputElement).checked;

  it("ticks headphones when they are detected, and leaves the meeting microphone empty", async () => {
    const { user } = renderApp({ screen: "home", ...ready({ devices: { phones: "ok" } }) });
    await user.click(await topBarStart());
    const dialog = await screen.findByRole("dialog", { name: PANEL });
    expect(dialogCheckbox(dialog, HEADPHONES)).toBe(true);
    expect(dialogCheckbox(dialog, MEETING_MIC)).toBe(false);
  });

  it("leaves both unticked when no headphones are detected", async () => {
    const { user } = renderApp({ screen: "home", ...noPhones() });
    await user.click(await topBarStart());
    const dialog = await screen.findByRole("dialog", { name: PANEL });
    expect(dialogCheckbox(dialog, HEADPHONES)).toBe(false);
    expect(dialogCheckbox(dialog, MEETING_MIC)).toBe(false);
  });
});

describe("Headphones answer reads a fresh setup check at every Start", () => {
  const isTicked = (root: HTMLElement) =>
    (within(root).getByRole("checkbox", { name: HEADPHONES }) as HTMLInputElement).checked;

  /** From now on `check_setup` reports that the headphones are gone. The cached report stays old. */
  function unplugHeadphones(transport: MockTransport) {
    const real = transport.invoke.bind(transport) as (
      cmd: string,
      args?: unknown,
    ) => Promise<unknown>;
    vi.spyOn(transport, "invoke").mockImplementation((async (cmd: string, args?: unknown) => {
      const result = await real(cmd, args);
      if (cmd !== "check_setup") return result;
      const status = result as SetupStatus;
      return {
        ...status,
        items: status.items.map((i) => (i.id === "phones" ? { ...i, state: "missing" } : i)),
      };
    }) as never);
  }

  it("leaves the dialog box empty when the headphones were unplugged after the first check", async () => {
    const { user, transport } = renderApp({
      screen: "home",
      ...ready({ devices: { phones: "ok" } }),
    });
    const start = await topBarStart();
    unplugHeadphones(transport);
    await user.click(start);
    const dialog = await screen.findByRole("dialog", { name: PANEL });
    expect(isTicked(dialog)).toBe(false);
  });

  it("leaves the Live panel box empty when the headphones were unplugged after the first check", async () => {
    const { user, transport } = renderApp({
      screen: "live",
      ...ready({ devices: { phones: "ok" } }),
    });
    const start = await liveStart();
    unplugHeadphones(transport);
    await user.click(start);
    const panel = await screen.findByRole("region", { name: PANEL });
    expect(isTicked(panel)).toBe(false);
  });

  it("leaves the Live panel box empty when the setup check cannot run", async () => {
    const { user, transport } = renderApp({
      screen: "live",
      ...ready({ devices: { phones: "ok" } }),
    });
    const start = await liveStart();
    const real = transport.invoke.bind(transport) as (c: string, a?: unknown) => Promise<unknown>;
    vi.spyOn(transport, "invoke").mockImplementation(((cmd: string, args?: unknown) =>
      cmd === "check_setup"
        ? Promise.reject(new Error("probe failed"))
        : real(cmd, args)) as never);
    await user.click(start);
    const panel = await screen.findByRole("region", { name: PANEL });
    expect(isTicked(panel)).toBe(false);
    expect(await screen.findByText(/probe failed/)).toBeTruthy();
  });

  it("does not open the Live panel when a meeting began during the setup check", async () => {
    const app = renderApp({ screen: "live", ...ready({ devices: { phones: "ok" } }) });
    const start = await liveStart();
    const real = app.transport.invoke.bind(app.transport) as (
      c: string,
      a?: unknown,
    ) => Promise<unknown>;
    let release: () => void = () => {};
    const gate = new Promise<void>((resolve) => (release = resolve));
    vi.spyOn(app.transport, "invoke").mockImplementation(((cmd: string, args?: unknown) =>
      cmd === "check_setup" ? gate.then(() => real(cmd, args)) : real(cmd, args)) as never);
    await app.user.click(start);
    await app.emit("meeting://status", { state: "running" });
    release();
    await screen.findByText("Meeting running.");
    // The panel is hidden while the meeting runs; it must not come back when the meeting stops.
    await app.emit("meeting://status", { state: "idle" });
    expect(await liveStart()).toBeTruthy();
    expect(screen.queryByRole("region", { name: PANEL })).toBeNull();
  });
});

describe("A failed Start-time setup check keeps the last good result", () => {
  it("shows the check-failed toast and leaves the sidebar status as it was", async () => {
    const { user, transport } = renderApp({
      screen: "home",
      ...ready({ devices: { phones: "ok" } }),
    });
    await screen.findByText("Everything is ready on this Mac.");
    const start = await topBarStart();
    const real = transport.invoke.bind(transport) as (c: string, a?: unknown) => Promise<unknown>;
    vi.spyOn(transport, "invoke").mockImplementation(((cmd: string, args?: unknown) =>
      cmd === "check_setup"
        ? Promise.reject(new Error("probe failed"))
        : real(cmd, args)) as never);
    await user.click(start);

    expect(await screen.findByText(/probe failed/)).toBeTruthy();
    expect(screen.queryByRole("dialog", { name: PANEL })).toBeNull();
    expect(screen.getByText("Everything is ready on this Mac.")).toBeTruthy();
  });
});

describe("Start-time setup checks: one per press, the newest wins, and the shell sees it", () => {
  type Phones = "ok" | "missing" | Error;
  const isTicked = (root: HTMLElement) =>
    (within(root).getByRole("checkbox", { name: HEADPHONES }) as HTMLInputElement).checked;
  /** The Setup entry's badge: how many setup items the shell's copy of the check finds not ready. */
  const setupBadge = () =>
    within(screen.getByRole("navigation", { name: "Main" }))
      .getByRole("button", { name: "Setup" })
      .querySelector(".chip")?.textContent ?? null;
  const flush = () => act(async () => new Promise<void>((resolve) => setTimeout(resolve, 0)));

  function checkSetupCalls(invoke: { mock: { calls: unknown[][] } }) {
    return invoke.mock.calls.filter(([cmd]) => cmd === "check_setup").length;
  }

  /**
   * Hold every `check_setup` until the test releases it with the headphones state that call
   * reports, so two checks can answer in either order.
   */
  function holdSetupChecks(transport: MockTransport) {
    const real = transport.invoke.bind(transport) as (c: string, a?: unknown) => Promise<unknown>;
    const held: ((phones: Phones) => void)[] = [];
    const invoke = vi.spyOn(transport, "invoke").mockImplementation((async (
      cmd: string,
      args?: unknown,
    ) => {
      if (cmd !== "check_setup") return real(cmd, args);
      const phones = await new Promise<Phones>((resolve) => held.push(resolve));
      if (phones instanceof Error) throw phones;
      const status = (await real(cmd, args)) as SetupStatus;
      return {
        ...status,
        items: status.items.map((i) => (i.id === "phones" ? { ...i, state: phones } : i)),
      };
    }) as never);
    return { held, invoke };
  }

  it("keeps the newer check's answer in the dialog when an older check returns after it", async () => {
    const { user, transport } = renderApp({
      screen: "home",
      ...ready({ devices: { phones: "ok" } }),
    });
    await screen.findByText("Everything is ready on this Mac.");
    const start = await topBarStart();
    const { held } = holdSetupChecks(transport);
    await user.click(start);
    await user.click(start);
    await vi.waitFor(() => expect(held).toHaveLength(2));

    held[1]("missing");
    const dialog = await screen.findByRole("dialog", { name: PANEL });
    expect(isTicked(dialog)).toBe(false);
    held[0]("ok");
    await flush();

    expect(isTicked(screen.getByRole("dialog", { name: PANEL }))).toBe(false);
    expect(setupBadge()).toBe("1");
  });

  it("keeps the newer check's answer on the Live panel when an older check returns after it", async () => {
    const { user, transport } = renderApp({
      screen: "live",
      ...ready({ devices: { phones: "ok" } }),
    });
    await screen.findByText("Everything is ready on this Mac.");
    const start = await liveStart();
    const { held } = holdSetupChecks(transport);
    await user.click(start);
    await user.click(start);
    await vi.waitFor(() => expect(held).toHaveLength(2));

    held[1]("missing");
    const panel = await screen.findByRole("region", { name: PANEL });
    expect(isTicked(panel)).toBe(false);
    held[0]("ok");
    await flush();

    expect(isTicked(screen.getByRole("region", { name: PANEL }))).toBe(false);
    expect(setupBadge()).toBe("1");
  });

  it("lets the top bar press win over an older Live press on the Live screen", async () => {
    const { user, transport } = renderApp({
      screen: "live",
      ...ready({ devices: { phones: "ok" } }),
    });
    await screen.findByText("Everything is ready on this Mac.");
    const live = await liveStart();
    const topBar = await topBarStart();
    const { held } = holdSetupChecks(transport);
    await user.click(live);
    await user.click(topBar);
    await vi.waitFor(() => expect(held).toHaveLength(2));

    held[1]("missing");
    const dialog = await screen.findByRole("dialog", { name: PANEL });
    expect(isTicked(dialog)).toBe(false);
    held[0]("ok");
    await flush();

    expect(screen.queryByRole("region", { name: PANEL })).toBeNull();
    expect(setupBadge()).toBe("1");
  });

  it("shows nothing from a Live check that returns after the owner left Live", async () => {
    const { user, transport } = renderApp({
      screen: "live",
      ...ready({ devices: { phones: "ok" } }),
    });
    await screen.findByText("Everything is ready on this Mac.");
    const start = await liveStart();
    const { held } = holdSetupChecks(transport);
    await user.click(start);
    await vi.waitFor(() => expect(held).toHaveLength(1));
    await user.click(
      within(screen.getByRole("navigation", { name: "Main" })).getByRole("button", {
        name: "Home",
      }),
    );
    held[0](new Error("probe failed"));
    await flush();

    expect(screen.queryByText(/probe failed/)).toBeNull();
  });

  it("keeps a top bar Start check in the shell when an older Setup screen check returns after it", async () => {
    const { user, transport } = renderApp({
      screen: "setup",
      ...ready({ devices: { phones: "ok" } }),
    });
    await screen.findByText("Everything is ready on this Mac.");
    const recheck = await screen.findByRole("button", { name: "Re-check" });
    const start = await topBarStart();
    const { held } = holdSetupChecks(transport);
    await user.click(recheck);
    await user.click(start);
    await vi.waitFor(() => expect(held).toHaveLength(2));

    held[1]("missing");
    await screen.findByRole("dialog", { name: PANEL });
    await vi.waitFor(() => expect(setupBadge()).toBe("1"));
    held[0]("ok");
    await flush();

    expect(setupBadge()).toBe("1");
  });

  it("keeps a Start check in the shell when an older Setup result lands with a finished download", async () => {
    const { user, transport } = renderApp({
      screen: "setup",
      ...ready({ devices: { phones: "ok" } }),
    });
    await screen.findByText("Everything is ready on this Mac.");
    const recheck = await screen.findByRole("button", { name: "Re-check" });
    const start = await topBarStart();
    const { held } = holdSetupChecks(transport);
    await user.click(recheck);
    await user.click(start);
    await vi.waitFor(() => expect(held).toHaveLength(2));
    held[1]("missing");
    await screen.findByRole("dialog", { name: PANEL });
    await vi.waitFor(() => expect(setupBadge()).toBe("1"));

    // The older Setup check's result and a finished download (which starts the next Setup
    // check) commit in one render.
    await act(async () => {
      held[0]("ok");
      await new Promise<void>((resolve) => setTimeout(resolve, 0));
      transport.emit("models://progress", {
        id: "enV",
        receivedBytes: 1,
        totalBytes: 1,
        state: "ok",
      });
    });
    await flush();

    expect(setupBadge()).toBe("1");
  });

  it("shows the Live panel's fresh check in the shell, as the dialog's does", async () => {
    const { user, transport } = renderApp({
      screen: "live",
      ...ready({ devices: { phones: "ok" } }),
    });
    await screen.findByText("Everything is ready on this Mac.");
    expect(setupBadge()).toBeNull();
    const start = await liveStart();
    const { held } = holdSetupChecks(transport);
    await user.click(start);
    await vi.waitFor(() => expect(held).toHaveLength(1));
    held[0]("missing");

    await screen.findByRole("region", { name: PANEL });
    await vi.waitFor(() => expect(setupBadge()).toBe("1"));
  });

  it("runs exactly one setup check per press of the top bar Start", async () => {
    const { user, transport } = renderApp({
      screen: "home",
      ...ready({ devices: { phones: "ok" } }),
    });
    await screen.findByText("Everything is ready on this Mac.");
    const start = await topBarStart();
    const { held, invoke } = holdSetupChecks(transport);
    await user.click(start);
    await vi.waitFor(() => expect(held).toHaveLength(1));
    held[0]("ok");
    await screen.findByRole("dialog", { name: PANEL });
    await flush();

    expect(checkSetupCalls(invoke)).toBe(1);
  });

  it("runs exactly one setup check per press of the Live Start", async () => {
    const { user, transport } = renderApp({
      screen: "live",
      ...ready({ devices: { phones: "ok" } }),
    });
    await screen.findByText("Everything is ready on this Mac.");
    const start = await liveStart();
    const { held, invoke } = holdSetupChecks(transport);
    await user.click(start);
    await vi.waitFor(() => expect(held).toHaveLength(1));
    held[0]("ok");
    await screen.findByRole("region", { name: PANEL });
    await flush();

    expect(checkSetupCalls(invoke)).toBe(1);
  });
});
