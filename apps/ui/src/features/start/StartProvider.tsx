import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from "react";
import { useAppState } from "../../app/AppState";
import { useSetupStatus } from "../../app/SetupStatusProvider";
import { useClient } from "../../ipc/ClientProvider";
import { toUiError } from "../../ipc/errors";
import { useSession } from "../../ipc/SessionProvider";
import type { MeetingMode, SetupStatus } from "../../ipc/types";
import { useT } from "../../shared/i18n";
import { Dialog } from "../../shared/ui";
import { StartPanelBody } from "./StartPanel";
import { headphonesDetected, toStartArgs, useStartForm } from "./startForm";

interface StartApi {
  /**
   * Press Start from any screen. Not ready: Setup opens with a toast (J1, S-04). Ready: the
   * "Before you start" dialog opens with `mode` selected. A setup check that cannot run shows a
   * toast and opens nothing.
   */
  requestStart: (mode?: MeetingMode) => Promise<void>;
}

const StartContext = createContext<StartApi | null>(null);

/** Owns the "Before you start" dialog, so the top bar and Home start a meeting the same way. */
export function StartProvider({ children }: { children: ReactNode }) {
  const { dispatch } = useAppState();
  const client = useClient();
  const { publish } = useSetupStatus();
  const { session, start, stop, showError, clearStartFailure } = useSession();
  const t = useT();
  const startForm = useStartForm();
  const { begin } = startForm;
  const [mode, setMode] = useState<MeetingMode>("both");
  // Read again after the setup check, so it must be the status of that moment.
  const sessionStatus = useRef(session.status);
  useLayoutEffect(() => {
    sessionStatus.current = session.status;
  }, [session.status]);

  const toast = useCallback(
    (message: string, kind: "info" | "error" = "info") =>
      dispatch({ type: "showToast", message, kind }),
    [dispatch],
  );

  const requestStart = useCallback(
    async (chosen: MeetingMode = "both") => {
      // A session that exists is shown, with its Stop, instead of a second start.
      const showSession = () => {
        if (sessionStatus.current === "idle") return false;
        dispatch({ type: "navigate", screen: "live" });
        return true;
      };
      if (showSession()) return;
      // A fresh check at every Start: the cached one can be old, and the headphones answer is
      // pre-filled from it (D-194), so a pair unplugged since then must not stay ticked.
      let status: SetupStatus;
      try {
        // Not `refresh()`: a failed check there replaces the last good result that the sidebar
        // shows. Here only a result that arrived is published.
        status = await client.checkSetup();
        publish(status);
      } catch (e) {
        // A session may have begun even when the setup check cannot run.
        if (showSession()) return;
        toast(t("start.checkFailed", { message: toUiError(e).message }), "error");
        return;
      }
      // A session may have begun during the check.
      if (showSession()) return;
      if (!status.canStart) {
        dispatch({ type: "navigate", screen: "setup" });
        toast(t("start.finishSetup", { groups: status.missingGroups.join(", ") }));
        return;
      }
      clearStartFailure();
      setMode(chosen);
      begin(headphonesDetected(status));
    },
    [client, publish, toast, t, dispatch, clearStartFailure, begin],
  );

  // A failed start belongs to the dialog that showed it. Closing it forgets the failure, and
  // cancels a start that is still waiting.
  const { close } = startForm;
  const pending = session.status === "starting";
  const closeDialog = useCallback(() => {
    if (pending) {
      stop().catch((e: unknown) => {
        const { message } = toUiError(e);
        toast(message, "error");
        showError(message);
      });
    }
    clearStartFailure();
    close();
  }, [pending, stop, toast, showError, clearStartFailure, close]);
  useEffect(() => clearStartFailure, [clearStartFailure]);

  const confirm = async () => {
    const outcome = await start(toStartArgs(mode, startForm.form));
    if (outcome.kind === "started") {
      close();
      dispatch({ type: "navigate", screen: "live" });
    }
  };

  const api = useMemo(() => ({ requestStart }), [requestStart]);
  return (
    <StartContext.Provider value={api}>
      {children}
      {startForm.open ? (
        <Dialog title={t("start.title")} onClose={closeDialog}>
          <StartPanelBody
            form={startForm.form}
            onChange={startForm.change}
            failure={session.startFailure}
            busy={session.status === "starting"}
            mode={mode}
            onModeChange={setMode}
            onConfirm={() => void confirm()}
            onCancel={closeDialog}
          />
        </Dialog>
      ) : null}
    </StartContext.Provider>
  );
}

export function useStart(): StartApi {
  const api = useContext(StartContext);
  if (!api) throw new Error("useStart needs a StartProvider");
  return api;
}
