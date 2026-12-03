import { useEffect, useRef, useState } from "react";
import { useClient } from "../ipc/ClientProvider";
import { useSession } from "../ipc/SessionProvider";
import { useAppState } from "./AppState";
import { navIdFor } from "./screens";
import { useSetupStatus } from "./SetupStatusProvider";
import { SidebarView, type LocalSetupState } from "./SidebarView";

/**
 * How many meetings the list holds, for the Meetings item. It is read when the sidebar opens and
 * once more each time a meeting stops, so the number follows a finished meeting. A failed read
 * keeps the last number and shows nothing: the Meetings screen has its own error text.
 */
function useMeetingCount(running: boolean): number | null {
  const client = useClient();
  const [count, setCount] = useState<number | null>(null);
  // The number of the newest read; only that read may set the count.
  const latest = useRef(0);
  useEffect(() => {
    // A start needs no read, and it must not drop one that is still pending.
    if (running && latest.current > 0) return;
    const request = ++latest.current;
    client.listMeetings().then(
      (meetings) => {
        if (request === latest.current) setCount(meetings.length);
      },
      () => {},
    );
  }, [client, running]);
  return count;
}

/** The sidebar with the shell's real state: the open screen, the setup check, the meeting. */
export function Sidebar() {
  const { state, dispatch } = useAppState();
  const { state: setup } = useSetupStatus();
  const { session } = useSession();
  const meetingRunning = session.status === "running" || session.status === "stopping";
  const meetingCount = useMeetingCount(meetingRunning);

  let setupCount: number | null = null;
  let setupState: LocalSetupState = setup.status === "loading" ? "checking" : "unknown";
  if (setup.status === "done") {
    setupCount = setup.data.items.filter((i) => i.state !== "ok").length;
    setupState = setup.data.canStart ? "ready" : "missing";
  }

  return (
    <SidebarView
      active={navIdFor(state.screen)}
      onNavigate={(screen) => dispatch({ type: "navigate", screen })}
      onOpenSettings={() => dispatch({ type: "openSettings" })}
      setupCount={setupCount}
      meetingCount={meetingCount}
      setupState={setupState}
      meetingRunning={meetingRunning}
      inert={state.settingsOpen}
    />
  );
}
