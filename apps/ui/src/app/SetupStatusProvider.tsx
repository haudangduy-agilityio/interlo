import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from "react";
import { useClient } from "../ipc/ClientProvider";
import { useSession } from "../ipc/SessionProvider";
import { toUiError } from "../ipc/errors";
import type { SetupStatus } from "../ipc/types";
import type { Async } from "../shared/useAsync";

/** One Start-time setup check. `stale`: a newer Start press replaced it, so it decides nothing. */
export type StartCheck =
  { kind: "ok"; status: SetupStatus } | { kind: "failed"; error: unknown } | { kind: "stale" };

interface SetupStatusApi {
  /** The last setup check: the sidebar badge, the Local-only card and Start read it. */
  state: Async<SetupStatus>;
  /** Check again now and return the result. A failed check also sets the error state. */
  refresh: () => Promise<SetupStatus>;
  /**
   * A screen that ran its own check passes the result here, with the number `beginCheck` gave
   * when that check began. Without a number it counts as begun now.
   */
  publish: (status: SetupStatus, write?: number) => void;
  /** Number a check that a screen runs itself, when it begins, so its result keeps its place. */
  beginCheck: () => number;
  /**
   * The fresh check of a Start press (D-198), shared by the Home dialog and the Live panel. A
   * result that arrived is published; a failure keeps the last good result. Only the newest
   * press decides: an older one returns `stale`, whichever Start button it came from.
   */
  checkForStart: () => Promise<StartCheck>;
}

const SetupStatusContext = createContext<SetupStatusApi | null>(null);

/**
 * The shell's copy of the setup check, for the sidebar badge, the Local-only card and Start. It
 * loads on mount and again when a model download finishes. The Setup screen and Live load the
 * check for themselves and the Setup screen publishes its result here.
 */
export function SetupStatusProvider({ children }: { children: ReactNode }) {
  const client = useClient();
  const { models } = useSession();
  const [state, setState] = useState<Async<SetupStatus>>({ status: "loading" });

  // Checks can return out of order. Each write is numbered when its check begins, and an
  // older one never replaces a newer one that has already been shown.
  const issued = useRef(0);
  const shown = useRef(0);
  const show = useCallback((write: number, next: Async<SetupStatus>) => {
    if (write <= shown.current) return;
    shown.current = write;
    setState(next);
  }, []);
  const startPresses = useRef(0);

  const refresh = useCallback(async () => {
    const write = ++issued.current;
    try {
      const data = await client.checkSetup();
      show(write, { status: "done", data });
      return data;
    } catch (e) {
      const error = toUiError(e);
      show(write, { status: "error", error });
      throw error;
    }
  }, [client, show]);

  // The first check runs here; a later one runs through `refresh`.
  useEffect(() => {
    let cancelled = false;
    const write = ++issued.current;
    client.checkSetup().then(
      (data) => {
        if (!cancelled) show(write, { status: "done", data });
      },
      (e: unknown) => {
        if (!cancelled) show(write, { status: "error", error: toUiError(e) });
      },
    );
    return () => {
      cancelled = true;
    };
  }, [client, models.finished, show]);

  const beginCheck = useCallback(() => ++issued.current, []);
  const publish = useCallback(
    (data: SetupStatus, write = ++issued.current) => show(write, { status: "done", data }),
    [show],
  );

  const checkForStart = useCallback(async (): Promise<StartCheck> => {
    const press = ++startPresses.current;
    const write = ++issued.current;
    try {
      const status = await client.checkSetup();
      // Not `refresh()`: a failed check there replaces the last good result that the sidebar
      // shows. Here only a result that arrived is shown.
      show(write, { status: "done", data: status });
      return press === startPresses.current ? { kind: "ok", status } : { kind: "stale" };
    } catch (error) {
      return press === startPresses.current ? { kind: "failed", error } : { kind: "stale" };
    }
  }, [client, show]);

  const value = useMemo(
    () => ({ state, refresh, publish, beginCheck, checkForStart }),
    [state, refresh, publish, beginCheck, checkForStart],
  );
  return <SetupStatusContext.Provider value={value}>{children}</SetupStatusContext.Provider>;
}

export function useSetupStatus(): SetupStatusApi {
  const api = useContext(SetupStatusContext);
  if (!api) throw new Error("useSetupStatus needs a SetupStatusProvider");
  return api;
}
