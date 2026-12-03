// @vitest-environment jsdom
// The English voice of a session as the Live screen shows it, from the shell events on.
import { screen, within } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { sampleModels } from "../../ipc/mockTransport";
import type { CaptionEvent, VoiceEvent } from "../../ipc/types";
import { renderApp } from "../../shared/testing/renderApp";

function runningSession() {
  const app = renderApp({ screen: "live" });
  app.emit("meeting://status", { state: "running" });
  return app;
}

const caption = (lineId: string, targetStatus: CaptionEvent["targetStatus"] = "done") => ({
  lineId,
  direction: "out" as const,
  isFinal: true,
  source: `Câu ${lineId}.`,
  target: targetStatus === "done" ? `Sentence ${lineId}.` : "",
  targetStatus,
  targetDelayMs: targetStatus === "done" ? 580 : null,
  delayMs: 540,
});

const waitingVoice = (lineId: string, status: "pending" | "notSpoken"): VoiceEvent => ({
  lineId,
  status,
  delayMs: null,
});
const startedVoice = (lineId: string, delayMs: number): VoiceEvent => ({
  lineId,
  status: "started",
  delayMs,
});

/** The caption row of a line, once the screen shows it. */
async function row(lineId: string): Promise<HTMLElement> {
  const source = await screen.findByText(`Câu ${lineId}.`);
  return source.closest("li") as HTMLElement;
}

const detail = async (lineId: string) =>
  (await row(lineId)).querySelector(".caption__meta")?.textContent;

const BEFORE_VOICE = "00:00 · You · VI 540 ms · EN 580 ms";

describe("the voice text of a caption line", () => {
  it("shows_voice_waiting_then_the_delay", async () => {
    const app = runningSession();
    app.emit("meeting://caption", caption("a"));
    expect(await detail("a")).toBe(BEFORE_VOICE);

    app.emit("meeting://voice", waitingVoice("a", "pending"));
    expect(await detail("a")).toBe(`${BEFORE_VOICE} · Voice waiting`);

    app.emit("meeting://voice", startedVoice("a", 3420));
    expect(await detail("a")).toBe(`${BEFORE_VOICE} · Voice 3420 ms`);
  });

  it("shows_not_spoken", async () => {
    const app = runningSession();
    app.emit("meeting://caption", caption("a"));
    app.emit("meeting://caption", caption("b"));
    app.emit("meeting://voice", waitingVoice("a", "pending"));
    app.emit("meeting://voice", waitingVoice("a", "notSpoken"));
    // A line can read "Not spoken" without ever waiting, for example when the queue is full.
    app.emit("meeting://voice", waitingVoice("b", "notSpoken"));

    expect(await detail("a")).toBe(`${BEFORE_VOICE} · Not spoken`);
    expect(await detail("b")).toBe(`${BEFORE_VOICE} · Not spoken`);
    expect(screen.queryByRole("alert")).toBeNull();
    expect(screen.queryByRole("button", { name: "Dismiss message" })).toBeNull();
  });

  it("shows_no_voice_text_without_english", async () => {
    const app = runningSession();
    const lines = [
      { lineId: "translating", targetStatus: "pending", shown: "translating" },
      { lineId: "failed", targetStatus: "failed", shown: "translation failed" },
      { lineId: "none", targetStatus: "none", shown: "not translated" },
    ] as const;
    for (const { lineId, targetStatus } of lines) {
      app.emit("meeting://caption", caption(lineId, targetStatus));
      app.emit("meeting://voice", waitingVoice(lineId, "pending"));
      app.emit("meeting://voice", startedVoice(lineId, 3420));
      app.emit("meeting://voice", waitingVoice(lineId, "notSpoken"));
    }

    for (const { lineId, shown } of lines) {
      const item = await row(lineId);
      expect(item.querySelector(".caption__tgt")?.textContent).toBe(shown);
      expect(item.querySelector(".caption__meta")?.textContent).toBe("00:00 · You · VI 540 ms");
      expect(item.textContent).not.toMatch(/Voice|Not spoken/);
    }
  });
});

describe("the order of voice states", () => {
  it("pending_voice_reads_not_spoken_at_the_end", async () => {
    const app = runningSession();
    for (const lineId of ["waiting", "heard", "quiet"])
      app.emit("meeting://caption", caption(lineId));
    app.emit("meeting://voice", waitingVoice("waiting", "pending"));
    app.emit("meeting://voice", startedVoice("heard", 3420));
    expect(await detail("waiting")).toBe(`${BEFORE_VOICE} · Voice waiting`);

    app.emit("meeting://status", { state: "idle" });

    expect(await detail("waiting")).toBe(`${BEFORE_VOICE} · Not spoken`);
    expect(await detail("heard")).toBe(`${BEFORE_VOICE} · Voice 3420 ms`);
    expect(await detail("quiet")).toBe(BEFORE_VOICE);
  });

  it("a_late_event_keeps_the_delay", async () => {
    const app = runningSession();
    app.emit("meeting://caption", caption("a"));
    app.emit("meeting://voice", startedVoice("a", 3420));
    const heard = `${BEFORE_VOICE} · Voice 3420 ms`;

    app.emit("meeting://voice", waitingVoice("a", "pending"));
    expect(await detail("a")).toBe(heard);
    app.emit("meeting://voice", startedVoice("a", 9000));
    expect(await detail("a")).toBe(heard);
    app.emit("meeting://caption", caption("a"));
    app.emit("meeting://status", { state: "idle" });
    app.emit("meeting://voice", waitingVoice("a", "pending"));
    expect(await detail("a")).toBe(heard);
  });

  it("not_spoken_replaces_a_started_delay", async () => {
    const app = runningSession();
    app.emit("meeting://caption", caption("a"));
    app.emit("meeting://voice", startedVoice("a", 3420));

    app.emit("meeting://voice", waitingVoice("a", "notSpoken"));
    expect(await detail("a")).toBe(`${BEFORE_VOICE} · Not spoken`);

    app.emit("meeting://voice", startedVoice("a", 3420));
    app.emit("meeting://voice", waitingVoice("a", "pending"));
    expect(await detail("a")).toBe(`${BEFORE_VOICE} · Not spoken`);
  });
});

/** The lines of the Status section, top to bottom. */
const statusLines = () =>
  Array.from(screen.getByRole("region", { name: "Status" }).querySelectorAll("p")).map(
    (p) => p.textContent,
  );

const LATENCY = { p50Ms: 820, p95Ms: 1450, target: { p50Ms: 900, p95Ms: 1800 } };
const SOURCE_LINE = "Vietnamese latency: median 820 ms, 95th percentile 1450 ms.";
const TARGET_LINE = "English latency: median 900 ms, 95th percentile 1800 ms.";
const VOICE_WAITING = "Voice latency: waiting for data.";

describe("the voice summary line", () => {
  it("shows_the_voice_summary_line", () => {
    const app = runningSession();
    app.emit("meeting://latency", { ...LATENCY, voice: { p50Ms: 3100, p95Ms: 5200 } });

    expect(statusLines()).toEqual([
      "State: Running.",
      SOURCE_LINE,
      TARGET_LINE,
      "Voice latency: median 3100 ms, 95th percentile 5200 ms.",
    ]);
  });

  it("shows_waiting_for_voice_data_before_the_first_sound", () => {
    const app = runningSession();
    expect(statusLines()).toEqual(["State: Running.", "Waiting for latency data.", VOICE_WAITING]);

    app.emit("meeting://latency", { ...LATENCY, voice: null });
    expect(statusLines()).toEqual(["State: Running.", SOURCE_LINE, TARGET_LINE, VOICE_WAITING]);
  });

  it("shows_the_idle_line_without_a_session", () => {
    const app = renderApp({ screen: "live" });
    const idle = ["State: Idle.", "Latency is shown while a meeting runs."];
    expect(statusLines()).toEqual(idle);

    app.emit("meeting://status", { state: "running" });
    app.emit("meeting://latency", { ...LATENCY, voice: { p50Ms: 3100, p95Ms: 5200 } });
    app.emit("meeting://status", { state: "idle" });
    expect(statusLines()).toEqual(idle);
  });
});

describe("the voice banners and the headphones check", () => {
  it("shows_the_two_voice_banners", async () => {
    const app = runningSession();
    const stopped = "English voice stopped. Captions and translation keep running.";
    const lost =
      "Headphones disconnected. The English voice stopped. Reconnect them, press Stop, then Start.";

    for (const message of [stopped, lost]) {
      app.emit("meeting://banner", { kind: "warning", message });
      const shown = screen.getAllByText(message);
      expect(shown).toHaveLength(1);
      const banner = shown[0].closest(".banner") as HTMLElement;
      expect(banner.className).toContain("banner--warning");
      expect(banner.getAttribute("role")).toBe("status");
      expect(within(banner).getByRole("button", { name: "Dismiss message" })).toBeTruthy();
    }
    // The screen holds one banner, and the session goes on under it.
    expect(screen.queryByText(stopped)).toBeNull();
    app.emit("meeting://caption", caption("after"));
    expect(await row("after")).toBeTruthy();
    expect(statusLines()[0]).toBe("State: Running.");
  });

  it("shows_the_headphones_fix_step", async () => {
    const refusal = "Confirm before starting: headphones in use.";
    const step = 'Choose headphones as the sound output of your Mac, then tick "I use headphones".';
    const app = renderApp({
      screen: "live",
      // No headphones on the default output, so the answer is not pre-filled (D-198).
      devices: { phones: "missing" },
      models: sampleModels().map((m) => ({ ...m, state: "ok" as const })),
    });
    await app.user.click(
      await within(screen.getByRole("main")).findByRole("button", { name: "Start meeting" }),
    );
    const panel = () => within(screen.getByRole("region", { name: "Before you start" }));
    await app.user.selectOptions(panel().getByRole("combobox", { name: "Meeting app" }), "desktop");
    await app.user.click(
      panel().getByRole("checkbox", { name: "My meeting app microphone is set to Interlo" }),
    );
    const refused = async () => {
      await app.user.click(panel().getByRole("button", { name: "Start now" }));
      const alert = await screen.findByRole("alert");
      expect(within(alert).getByText(refusal)).toBeTruthy();
      expect(
        within(alert)
          .getAllByRole("listitem")
          .map((li) => li.textContent),
      ).toEqual([step]);
    };

    await refused();

    // The shell also refuses a ticked box when the sound output is not headphones.
    app.transport.failCommand("start_meeting", {
      code: "START_CHECK_FAILED",
      message: refusal,
      details: ["headphones"],
    });
    await app.user.click(panel().getByRole("checkbox", { name: "I use headphones" }));
    await refused();
    expect(statusLines()[0]).toBe("State: Idle.");
  });
});
