import { useCallback, useEffect, useRef, useState } from "react";
import { useToast } from "../../app/AppState";
import { useSetupStatus } from "../../app/SetupStatusProvider";
import { useClient } from "../../ipc/ClientProvider";
import { SETUP_ITEM_LABEL_KEY } from "../../ipc/labels";
import { useSession } from "../../ipc/SessionProvider";
import { SETUP_ITEM_IDS, type SetupItemId } from "../../ipc/types";
import { useT } from "../../shared/i18n";
import { useActionFailure } from "../../shared/useActionFailure";
import { useAsync } from "../../shared/useAsync";
import { useModelDownloads } from "../models";
import { SetupView, type TestPhraseState } from "./SetupView";

export function SetupScreen() {
  const client = useClient();
  const { models, session } = useSession();
  const t = useT();
  const toast = useToast();
  const labelOf = (id: string): string =>
    (SETUP_ITEM_IDS as readonly string[]).includes(id)
      ? t(SETUP_ITEM_LABEL_KEY[id as SetupItemId])
      : id;
  // `finished` loads the list again when a download ends, so the row shows its new state.
  const { state, reload } = useAsync(() => client.checkSetup(), [client, models.finished]);
  const downloads = useModelDownloads(client, reload, labelOf);
  // The sidebar badge and the Start gate read the shell's copy of the setup check. Keep it current.
  const { publish } = useSetupStatus();
  useEffect(() => {
    if (state.status === "done") publish(state.data);
  }, [state, publish]);

  const { banner: testBanner, fail: failTest, clear: clearTest } = useActionFailure();
  const [testPhrase, setTestPhrase] = useState<TestPhraseState>("idle");
  const playingTimer = useRef<number | undefined>(undefined);
  // An answer that arrives after the owner left Setup changes nothing.
  const mounted = useRef(true);
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
      window.clearTimeout(playingTimer.current);
    };
  }, []);
  const playTest = useCallback(() => {
    clearTest();
    setTestPhrase("loading");
    client.playTestPhrase().then(
      ({ durationMs }) => {
        if (!mounted.current) return;
        setTestPhrase("playing");
        toast(t("setup.playTest.toast"));
        playingTimer.current = window.setTimeout(() => setTestPhrase("idle"), durationMs);
      },
      (error: unknown) => {
        if (!mounted.current) return;
        setTestPhrase("idle");
        failTest(error);
        // A refusal can mean the voice or the headphones changed: show the rows as they are now.
        reload();
      },
    );
  }, [client, reload, t, clearTest, failTest, toast]);

  return (
    <>
      <SetupView
        status={state}
        error={testBanner ?? downloads.error}
        progress={downloads.progress}
        onRecheck={() => {
          downloads.clearError();
          clearTest();
          reload();
        }}
        onDownload={downloads.licence.request}
        onCancel={downloads.cancel}
        canDownloadModels={client.canDownloadModels}
        testPhrase={testPhrase}
        meetingActive={session.status !== "idle"}
        onPlayTest={playTest}
      />
      {downloads.licence.dialog}
    </>
  );
}
