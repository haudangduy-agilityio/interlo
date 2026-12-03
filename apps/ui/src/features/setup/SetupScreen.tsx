import { useEffect, useRef } from "react";
import { useSetupStatus } from "../../app/SetupStatusProvider";
import { useClient } from "../../ipc/ClientProvider";
import { SETUP_ITEM_LABEL_KEY } from "../../ipc/labels";
import { useSession } from "../../ipc/SessionProvider";
import { SETUP_ITEM_IDS, type SetupItemId, type SetupStatus } from "../../ipc/types";
import { useT } from "../../shared/i18n";
import { useAsync } from "../../shared/useAsync";
import { useModelDownloads } from "../models";
import { SetupView } from "./SetupView";

export function SetupScreen() {
  const client = useClient();
  const { models } = useSession();
  const t = useT();
  const labelOf = (id: string): string =>
    (SETUP_ITEM_IDS as readonly string[]).includes(id)
      ? t(SETUP_ITEM_LABEL_KEY[id as SetupItemId])
      : id;
  // The sidebar badge and the Start gate read the shell's copy of the setup check. Keep it current,
  // with the number taken when this check began: a Start check made after it stays in place.
  const { publish, beginCheck } = useSetupStatus();
  // Each result keeps its own number: the next check can begin in the render that shows it.
  const writes = useRef(new WeakMap<SetupStatus, number>());
  // `finished` loads the list again when a download ends, so the row shows its new state.
  const { state, reload } = useAsync(() => {
    const write = beginCheck();
    return client.checkSetup().then((status) => {
      writes.current.set(status, write);
      return status;
    });
  }, [client, models.finished]);
  const downloads = useModelDownloads(client, reload, labelOf);
  useEffect(() => {
    if (state.status === "done") publish(state.data, writes.current.get(state.data));
  }, [state, publish]);

  return (
    <>
      <SetupView
        status={state}
        error={downloads.error}
        progress={downloads.progress}
        onRecheck={() => {
          downloads.clearError();
          reload();
        }}
        onDownload={downloads.licence.request}
        onCancel={downloads.cancel}
        canDownloadModels={client.canDownloadModels}
      />
      {downloads.licence.dialog}
    </>
  );
}
