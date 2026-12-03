// @vitest-environment jsdom
import { screen, waitFor, within } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { sampleModels } from "../../ipc/mockTransport";
import type { IpcError } from "../../ipc/types";
import { renderApp } from "../../shared/testing/renderApp";

/** Every model is ready, so the English voice is too. */
const READY = { models: sampleModels().map((m) => ({ ...m, state: "ok" as const })) };

const NO_HEADPHONES: IpcError = {
  code: "START_CHECK_FAILED",
  message: "No headphones detected. Connect headphones, then press Re-check.",
  details: ["headphones"],
};

/** Long enough that a test sees Playing… on a loaded machine. */
const PLAY_MS = 300;

const finishCard = () => screen.findByRole("region", { name: "Check and finish" });
const playButton = async () =>
  within(await finishCard()).getByRole("button", {
    name: /Play test phrase|Loading voice|Playing/,
  }) as HTMLButtonElement;
const count = (list: readonly string[], cmd: string) => list.filter((c) => c === cmd).length;

describe("Play test phrase on the Setup screen (TASK-289)", () => {
  // AC-4
  it("a press calls the shell once and reads Loading voice… while the call is pending", async () => {
    const { user, transport } = renderApp({ ...READY, screen: "setup", testPhraseMs: PLAY_MS });
    const release = transport.holdCommand("play_test_phrase");
    await waitFor(async () => expect((await playButton()).disabled).toBe(false));
    await user.click(await playButton());
    const button = await playButton();
    expect(button.textContent).toBe("Loading voice…");
    expect(button.disabled).toBe(true);
    expect(count(transport.invoked, "play_test_phrase")).toBe(1);
    release();
    await waitFor(async () => expect((await playButton()).textContent).toBe("Playing…"));
  });

  // AC-5
  it("the answer shows Playing… and the toast, then the button returns", async () => {
    const { user, transport } = renderApp({ ...READY, screen: "setup", testPhraseMs: PLAY_MS });
    await waitFor(async () => expect((await playButton()).disabled).toBe(false));
    await user.click(await playButton());
    await waitFor(async () => {
      const button = await playButton();
      expect([button.textContent, button.disabled]).toEqual(["Playing…", true]);
    });
    const toast = await screen.findByText("Playing the test phrase through your English voice.");
    expect(toast.closest(".toast")?.getAttribute("role")).toBe("status");
    await waitFor(async () => expect((await playButton()).textContent).toBe("Play test phrase"));
    expect((await playButton()).disabled).toBe(false);
    expect(count(transport.invoked, "play_test_phrase")).toBe(1);
  });

  // AC-5, AC-15: the answer's length covers the shell's whole play.
  it("a press right after Playing… ends is accepted", async () => {
    const { user, transport } = renderApp({ ...READY, screen: "setup", testPhraseMs: PLAY_MS });
    await waitFor(async () => expect((await playButton()).disabled).toBe(false));
    await user.click(await playButton());
    await waitFor(async () => expect((await playButton()).textContent).toBe("Playing…"));
    await waitFor(async () => expect((await playButton()).disabled).toBe(false));
    await user.click(await playButton());
    await waitFor(async () => expect((await playButton()).textContent).toBe("Playing…"));
    expect(screen.queryByRole("alert")).toBeNull();
    expect(count(transport.rejected, "play_test_phrase")).toBe(0);
    expect(count(transport.invoked, "play_test_phrase")).toBe(2);
  });

  it("an answer after the owner left Setup changes nothing", async () => {
    const { user, transport } = renderApp({ ...READY, screen: "setup", testPhraseMs: PLAY_MS });
    const release = transport.holdCommand("play_test_phrase");
    await waitFor(async () => expect((await playButton()).disabled).toBe(false));
    await user.click(await playButton());
    await user.click(screen.getByRole("button", { name: "Home" }));
    release();
    await new Promise((resolve) => setTimeout(resolve, 100));
    expect(screen.queryByText("Playing the test phrase through your English voice.")).toBeNull();
  });

  // AC-16
  it("a refused play shows the banner and checks the setup again", async () => {
    const { user, transport } = renderApp({
      ...READY,
      screen: "setup",
      failing: { play_test_phrase: NO_HEADPHONES },
    });
    await waitFor(async () => expect((await playButton()).disabled).toBe(false));
    const checks = count(transport.invoked, "check_setup");
    await user.click(await playButton());
    const alert = await screen.findByRole("alert");
    expect(within(alert).getByText(NO_HEADPHONES.message)).toBeTruthy();
    await waitFor(() => expect(count(transport.invoked, "check_setup")).toBe(checks + 1));
    const button = await playButton();
    expect(button.textContent).toBe("Play test phrase");
    expect(button.disabled).toBe(false);
  });

  // AC-3
  it.each(["starting", "running"])("is disabled while a meeting is %s", async (state) => {
    const { emit } = renderApp({ ...READY, screen: "setup" });
    await waitFor(async () => expect((await playButton()).disabled).toBe(false));
    await emit("meeting://status", { state });
    await waitFor(async () => expect((await playButton()).disabled).toBe(true));
    const button = await playButton();
    const hint = document.getElementById(button.getAttribute("aria-describedby") ?? "");
    expect(hint?.textContent).toBe("Not available during a meeting.");
  });
});
