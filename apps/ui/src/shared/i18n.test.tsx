// @vitest-environment jsdom
import { act, cleanup, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";
import { formatDateTime } from "./format";
import { LanguageProvider, localeFor, translate, useLanguage, useT } from "./i18n";
import { en } from "./messages.en";
import { vi } from "./messages.vi";

afterEach(cleanup);

function Probe() {
  const { language, setLanguage } = useLanguage();
  const t = useT();
  return (
    <div>
      <p>language:{language}</p>
      <p>text:{t("nav.home")}</p>
      <button onClick={() => setLanguage("vi")}>to vi</button>
      <button onClick={() => setLanguage("en")}>to en</button>
    </div>
  );
}

describe("translate", () => {
  it("gives the English text and fills in {name} values", () => {
    expect(translate("en", "nav.home")).toBe("Home");
    expect(translate("en", "live.latency", { p50: 820, p95: 1450 })).toBe(
      "Vietnamese latency: median 820 ms, 95th percentile 1450 ms.",
    );
  });

  it("leaves a placeholder in place when no value is given for it", () => {
    expect(translate("en", "setup.downloadNamed", {})).toBe("Download {name}");
  });

  it("the Vietnamese dictionary has exactly the keys of the English one", () => {
    expect(Object.keys(vi).sort()).toEqual(Object.keys(en).sort());
  });
});

// TASK-272 AC-9: the one action that runs the setup check again is called "Re-check".
describe("Setup copy", () => {
  it("no English message says Check again", () => {
    const hits = Object.entries(en).filter(([, text]) => text.includes("Check again"));
    expect(hits).toEqual([]);
  });

  it("the fix sentences and the steps that named the action say Re-check", () => {
    for (const key of [
      "setup.step3",
      "setup.fix.mic",
      "setup.fix.capture",
      "setup.fix.vmic",
      "setup.fix.model",
      "setup.fix.installing",
    ] as const)
      expect(en[key]).toContain("Re-check");
  });

  it("has the wireframe texts of the Setup page and the shell in English", () => {
    const expected: Record<string, string> = {
      "setup.title": "Set up Interlo",
      "setup.ready": "{count} of 8 ready",
      "setup.recheck": "Re-check",
      "setup.playTest": "Play test phrase",
      "setup.finish": "Finish setup",
      "setup.grantAccess": "Grant access",
      "setup.install": "Install",
      "setup.granting": "Granting",
      "setup.nonCommercial": "Non-commercial data",
      "setup.card.vmic.title": "Virtual microphone",
      "setup.card.vmic.sub":
        "Two virtual devices: one carries meeting audio in, one carries your English voice out.",
      "setup.card.models.title": "Models",
      "setup.card.models.sub": "Downloads start only when you press the button.",
      "setup.card.permissions.title": "Permissions",
      "setup.card.finish.title": "Check and finish",
      "setup.card.finish.sub": "Play a test phrase through your English voice, then finish.",
      "setup.row.mic.title": "Microphone",
      "setup.row.mic.desc": "Your headset mic or the Mac's microphone.",
      "setup.row.capture.title": "Meeting audio: process tap or 2-channel device",
      "setup.row.capture.desc":
        "Carries the meeting audio into Interlo. One working route is enough.",
      "setup.row.vmic.title": "Virtual microphone (16 channels)",
      "setup.row.vmic.desc":
        "Carries your English voice into the meeting. Install once with the admin password.",
      "setup.row.phones.title": "Headphones",
      "setup.row.phones.desc": "Required. A speaker would loop back into the microphone.",
      "setup.row.sr.title": "Speech recognition",
      "setup.row.sr.desc": "Local model, about 1.5 GB.",
      "setup.row.tr.title": "Translation",
      "setup.row.tr.desc": "Local model, about 0.5 GB.",
      "setup.row.enV.title": "English voices",
      "setup.row.enV.desc": "Your voice to partners.",
      "setup.row.viV.title": "Vietnamese voices",
      "setup.row.viV.desc": "About 0.9 GB. Voices stay on this Mac.",
      "setup.permissions.mic.desc": "Needed to hear you.",
      "setup.permissions.network": "Network is used only for model downloads you start.",
      "shell.modelsRam": "Models RAM",
      "topbar.theme": "Switch light or dark",
    };
    const text = en as Record<string, string>;
    for (const [key, value] of Object.entries(expected)) expect(text[key], key).toBe(value);
  });

  it("no longer has the two banners the page dropped", () => {
    expect("setup.complete" in en).toBe(false);
    expect("setup.notOnYet" in en).toBe(false);
    expect("setup.checkAgain" in en).toBe(false);
  });
});

describe("LanguageProvider", () => {
  it("sets <html lang> to the language, and changes it when the language changes", () => {
    render(
      <LanguageProvider>
        <Probe />
      </LanguageProvider>,
    );
    expect(document.documentElement.lang).toBe("en");
    act(() => screen.getByRole("button", { name: "to vi" }).click());
    expect(document.documentElement.lang).toBe("vi");
    expect(screen.getByText("language:vi")).toBeTruthy();
    act(() => screen.getByRole("button", { name: "to en" }).click());
    expect(document.documentElement.lang).toBe("en");
  });

  it("starts in the language it is given", () => {
    render(
      <LanguageProvider initial="vi">
        <Probe />
      </LanguageProvider>,
    );
    expect(document.documentElement.lang).toBe("vi");
  });

  it("speaks English without a provider", () => {
    render(<Probe />);
    expect(screen.getByText("language:en")).toBeTruthy();
    expect(screen.getByText("text:Home")).toBeTruthy();
  });
});

describe("dates follow the interface language", () => {
  const ms = Date.UTC(2026, 10, 16, 9, 30, 0);

  it("formats with the locale of each language", () => {
    expect(localeFor("en")).toBe("en-US");
    expect(localeFor("vi")).toBe("vi-VN");
    expect(formatDateTime(ms, "vi")).toBe(
      new Date(ms).toLocaleString("vi-VN", { dateStyle: "medium", timeStyle: "short" }),
    );
    expect(formatDateTime(ms, "vi")).not.toBe(formatDateTime(ms, "en"));
  });

  it("uses English when no language is given", () => {
    expect(formatDateTime(ms)).toBe(formatDateTime(ms, "en"));
  });
});
