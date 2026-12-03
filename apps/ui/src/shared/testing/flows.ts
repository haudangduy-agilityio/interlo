import { screen, within } from "@testing-library/react";
import type { UserEvent } from "@testing-library/user-event";

/** Tick a checkbox only when it is not ticked yet, so a pre-filled answer stays ticked. */
export async function ensureChecked(
  user: UserEvent,
  container: HTMLElement,
  name: string,
): Promise<void> {
  const box = within(container).getByRole("checkbox", { name }) as HTMLInputElement;
  if (!box.checked) await user.click(box);
}

/** Fill the "Before you start" panel so every per-meeting check passes, then confirm. */
export async function confirmStartPanel(user: UserEvent): Promise<void> {
  const panel = await screen.findByRole("region", { name: "Before you start" });
  await user.selectOptions(within(panel).getByRole("combobox", { name: "Meeting app" }), "browser");
  await ensureChecked(user, panel, "I use headphones");
  await ensureChecked(user, panel, "My meeting app microphone is set to Interlo");
  await user.click(within(panel).getByRole("button", { name: "Start now" }));
}

/**
 * The Start button of the Live screen itself. The top bar has a Start button with the same
 * name, so the Live one is found inside the main area.
 */
export function liveStartButton(): Promise<HTMLElement> {
  return within(screen.getByRole("main")).findByRole("button", { name: "Start meeting" });
}

/** Press Start on the Live screen, then confirm the panel. */
export async function startMeetingFromLive(user: UserEvent): Promise<void> {
  await user.click(await liveStartButton());
  await confirmStartPanel(user);
}

/** Accept the licence in the open download dialog and confirm the download. */
export async function acceptLicenceAndDownload(user: UserEvent): Promise<void> {
  const dialog = await screen.findByRole("dialog", { name: /^Download / });
  await user.click(within(dialog).getByRole("checkbox", { name: "I accept this licence" }));
  await user.click(within(dialog).getByRole("button", { name: "Download" }));
}
