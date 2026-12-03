import { useCallback, useEffect, useRef } from "react";
import { useSetupStatus, type StartCheck } from "../../app/SetupStatusProvider";

export type { StartCheck };

/**
 * The fresh setup check of a Start press (D-198). The shell orders the presses of every Start
 * button; this adds that a check still running when its screen closes decides nothing there.
 */
export function useFreshSetupCheck(): () => Promise<StartCheck> {
  const { checkForStart } = useSetupStatus();
  const mounted = useRef(true);
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);
  return useCallback(async () => {
    const check = await checkForStart();
    return mounted.current ? check : { kind: "stale" };
  }, [checkForStart]);
}
