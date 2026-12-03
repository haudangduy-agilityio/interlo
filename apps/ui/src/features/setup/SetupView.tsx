import { SETUP_ITEM_LABEL_KEY, setupFixKey } from "../../ipc/labels";
import type {
  ModelsProgressEvent,
  SetupItem,
  SetupItemId,
  SetupItemState,
  SetupStatus,
} from "../../ipc/types";
import { useId, useState, type ReactNode } from "react";
import { useT, type MessageKey } from "../../shared/i18n";
import type { Async } from "../../shared/useAsync";
import { ModelDownloadControl, ModelProgressLine, isModelActive } from "../models";
import { withNoBreak } from "./noBreak";
import {
  ActionErrorBanner,
  AsyncContent,
  Banner,
  Button,
  Chip,
  EmptyState,
  Icon,
  type ActionErrorBannerProps,
} from "../../shared/ui";

export interface SetupViewProps {
  status: Async<SetupStatus>;
  /** The last failed action, such as a refused download. */
  error?: ActionErrorBannerProps;
  /** The latest `models://progress` event of each model. */
  progress?: Readonly<Record<string, ModelsProgressEvent>>;
  onRecheck: () => void;
  onDownload: (id: string) => void;
  onCancel?: (id: string) => void;
  canDownloadModels?: boolean;
  /** Where the test phrase is: idle, waiting for the voice, or sounding. */
  testPhrase?: TestPhraseState;
  /** A meeting is starting or running. */
  meetingActive?: boolean;
  onPlayTest?: () => void;
}

export type TestPhraseState = "idle" | "loading" | "playing";

const TEST_PHRASE_TEXT: Record<TestPhraseState, MessageKey> = {
  idle: "setup.playTest",
  loading: "setup.playTest.loading",
  playing: "setup.playTest.playing",
};

const NO_PROGRESS: Readonly<Record<string, ModelsProgressEvent>> = {};
const NO_CANCEL = () => {};
const NO_PLAY = () => {};

/**
 * Speaks the test phrase on the headphones. It needs the English voice and headphones as the
 * default output, and never runs beside a meeting. A disabled button says why.
 */
function PlayTestButton({
  items,
  state,
  meetingActive,
  onPlay,
}: {
  items: readonly SetupItem[];
  state: TestPhraseState;
  meetingActive: boolean;
  onPlay: () => void;
}) {
  const t = useT();
  const hintId = useId();
  const ready = (id: SetupItemId) => items.some((i) => i.id === id && i.state === "ok");
  const hint: MessageKey | null = meetingActive
    ? "setup.playTest.meeting"
    : ready("enV") && ready("phones")
      ? null
      : "setup.playTest.needs";
  const disabled = hint !== null || state !== "idle";
  return (
    <>
      <Button
        onClick={onPlay}
        disabled={disabled}
        aria-busy={state === "loading" || undefined}
        aria-describedby={hint ? hintId : undefined}
        title={hint ? t(hint) : undefined}
      >
        <Icon name="volume" size={14} />
        {t(TEST_PHRASE_TEXT[state])}
      </Button>
      {hint ? (
        <span id={hintId} className="sr-only">
          {t(hint)}
        </span>
      ) : null}
    </>
  );
}

const STATE_LABEL: Record<SetupItemState, MessageKey> = {
  ok: "setup.state.ok",
  missing: "setup.state.missing",
  installing: "setup.state.installing",
  error: "setup.state.error",
};

/** The two item cards, in the order of the numbers 1 to 8. The shell's order does not matter. */
const VIRTUAL_MIC_ROWS: readonly SetupItemId[] = ["mic", "capture", "vmic", "phones"];
const MODEL_ROWS: readonly SetupItemId[] = ["sr", "tr", "enV", "viV"];

const ROW_TEXT: Record<SetupItemId, { title: MessageKey; desc: MessageKey }> = {
  mic: { title: "setup.row.mic.title", desc: "setup.row.mic.desc" },
  capture: { title: "setup.row.capture.title", desc: "setup.row.capture.desc" },
  vmic: { title: "setup.row.vmic.title", desc: "setup.row.vmic.desc" },
  phones: { title: "setup.row.phones.title", desc: "setup.row.phones.desc" },
  sr: { title: "setup.row.sr.title", desc: "setup.row.sr.desc" },
  tr: { title: "setup.row.tr.title", desc: "setup.row.tr.desc" },
  enV: { title: "setup.row.enV.title", desc: "setup.row.enV.desc" },
  viV: { title: "setup.row.viV.title", desc: "setup.row.viV.desc" },
};

// The app cannot install a virtual audio device itself, so the owner follows these steps.
const VIRTUAL_MIC_STEPS: readonly MessageKey[] = ["setup.step1", "setup.step2", "setup.step3"];

function SetupSteps() {
  const t = useT();
  const recheck = t("setup.recheck");
  return (
    <ol className="steps" aria-label={t("setup.stepsLabel")}>
      {VIRTUAL_MIC_STEPS.map((step) => (
        <li key={step}>{withNoBreak(t(step), recheck)}</li>
      ))}
    </ol>
  );
}

function Card({ title, sub, children }: { title: string; sub?: string; children: ReactNode }) {
  const id = useId();
  return (
    <section className="card" aria-labelledby={id}>
      <h2 id={id}>{title}</h2>
      {sub ? <p className="card__sub">{sub}</p> : null}
      {children}
    </section>
  );
}

interface StepRowProps {
  /** The text of the circle when the row is not done: the row number, or "!". */
  mark: string;
  done: boolean;
  title: string;
  desc: ReactNode;
  /** Extra muted lines under the description: the detected device, the fix sentence. */
  more?: ReactNode;
  /** The right cell: a chip, an action, or both. */
  act?: ReactNode;
  /** A block under the whole row, such as the setup steps. */
  below?: ReactNode;
}

function StepRow({ mark, done, title, desc, more, act, below }: StepRowProps) {
  return (
    <li className="step">
      <span className={done ? "step__n step__n--done" : "step__n"} aria-hidden="true">
        {done ? <Icon name="check" size={13} /> : mark}
      </span>
      <div className="step__body">
        <b className="step__title">{title}</b>
        <div className="step__desc">{desc}</div>
        {more}
      </div>
      <div className="step__act">{act}</div>
      {below}
    </li>
  );
}

interface ItemRowProps {
  n: number;
  item: SetupItem;
  progress: Readonly<Record<string, ModelsProgressEvent>>;
  onDownload: (id: string) => void;
  onCancel: (id: string) => void;
  canDownloadModels: boolean;
}

/** The chip of the right cell, for the three states that have one. */
function StateChip({ state }: { state: SetupItemState }) {
  const t = useT();
  if (state === "ok") return <Chip kind="ok">{t(STATE_LABEL.ok)}</Chip>;
  if (state === "error") return <Chip kind="error">{t(STATE_LABEL.error)}</Chip>;
  if (state === "installing")
    return (
      <Chip kind="warning">
        <span className="spin" aria-hidden="true" />
        {t(STATE_LABEL.installing)}
      </Chip>
    );
  return null;
}

function ItemRow({ n, item, progress, onDownload, onCancel, canDownloadModels }: ItemRowProps) {
  const [stepsOpen, setStepsOpen] = useState(false);
  const t = useT();
  const recheck = t("setup.recheck");
  const text = ROW_TEXT[item.id];
  // A running download is "installing" even when the list has not caught up yet.
  const event = progress[item.id];
  const running = item.group === "models" && isModelActive(item.state, event);
  const state: SetupItemState = running ? "installing" : item.state;
  const notReady = state === "missing" || state === "error";
  const needsSteps = item.id === "vmic" && notReady;
  const downloadBlocked = item.group === "models" && notReady && !canDownloadModels;
  const fixKey = downloadBlocked
    ? "models.downloadUnavailable"
    : setupFixKey({ id: item.id, state });
  // Microphone and meeting audio have no behaviour yet: the button is drawn, disabled.
  const grant = item.id === "mic" ? "setup.grantAccess" : "setup.install";
  const stubbed = (item.id === "mic" || item.id === "capture") && notReady;
  return (
    <StepRow
      mark={String(n)}
      done={state === "ok"}
      title={t(text.title)}
      desc={
        <>
          {t(text.desc)}
          {item.id === "tr" ? (
            <>
              {" "}
              <Chip kind="warning">{t("setup.nonCommercial")}</Chip>
            </>
          ) : null}
        </>
      }
      more={
        <>
          {item.detail ? <div className="step__detail muted">{item.detail}</div> : null}
          {state !== "ok" ? (
            <p className="setup-fix muted">{withNoBreak(t(fixKey), recheck)}</p>
          ) : null}
        </>
      }
      act={
        <>
          {state === "missing" ? (
            <span className="sr-only">{t(STATE_LABEL.missing)}</span>
          ) : (
            <StateChip state={state} />
          )}
          {stubbed ? (
            <Button size="sm" unavailable>
              {t(grant)}
            </Button>
          ) : null}
          {item.group === "models" ? (
            <ModelDownloadControl
              id={item.id}
              label={t(SETUP_ITEM_LABEL_KEY[item.id])}
              state={item.state}
              event={event}
              onDownload={onDownload}
              onCancel={onCancel}
              unavailable={!canDownloadModels}
              compact
            />
          ) : null}
          {needsSteps ? (
            <Button size="sm" aria-expanded={stepsOpen} onClick={() => setStepsOpen((o) => !o)}>
              {stepsOpen ? t("setup.hideSteps") : t("setup.showSteps")}
            </Button>
          ) : null}
        </>
      }
      below={
        <>
          {running ? (
            <ModelProgressLine
              label={t(SETUP_ITEM_LABEL_KEY[item.id])}
              event={event}
              onCancel={() => onCancel(item.id)}
            />
          ) : null}
          {needsSteps && stepsOpen ? <SetupSteps /> : null}
        </>
      }
    />
  );
}

/** The Permissions card: the microphone again, with the macOS permission it needs. */
function PermissionsCard({ mic }: { mic: SetupItem | undefined }) {
  const t = useT();
  return (
    <Card title={t("setup.card.permissions.title")}>
      <ul className="step-list">
        {mic ? (
          <StepRow
            mark="!"
            done={mic.state === "ok"}
            title={t("setup.row.mic.title")}
            desc={t("setup.permissions.mic.desc")}
            act={
              <>
                {mic.state === "missing" ? (
                  <span className="sr-only">{t(STATE_LABEL.missing)}</span>
                ) : null}
                {mic.state === "ok" ? <Chip kind="ok">{t(STATE_LABEL.ok)}</Chip> : null}
                {mic.state === "installing" ? (
                  <Chip kind="warning">{t("setup.granting")}</Chip>
                ) : null}
                {mic.state === "error" ? <Chip kind="error">{t(STATE_LABEL.error)}</Chip> : null}
                {mic.state === "missing" || mic.state === "error" ? (
                  <Button size="sm" unavailable>
                    {t("setup.grantAccess")}
                  </Button>
                ) : null}
              </>
            }
          />
        ) : null}
      </ul>
      <Banner kind="info">
        <Icon name="shield" size={16} />
        <span>{t("setup.permissions.network")}</span>
      </Banner>
    </Card>
  );
}

export function SetupView({
  status,
  error,
  progress = NO_PROGRESS,
  onRecheck,
  onDownload,
  onCancel = NO_CANCEL,
  canDownloadModels = true,
  testPhrase = "idle",
  meetingActive = false,
  onPlayTest = NO_PLAY,
}: SetupViewProps) {
  const t = useT();
  const items = status.status === "done" ? status.data.items : [];
  const readyCount = items.filter((i) => i.state === "ok").length;
  const itemRows = (ids: readonly SetupItemId[], first: number, list: readonly SetupItem[]) =>
    ids.flatMap((id, index) => {
      const item = list.find((i) => i.id === id);
      return item
        ? [
            <ItemRow
              key={id}
              n={first + index}
              item={item}
              progress={progress}
              onDownload={onDownload}
              onCancel={onCancel}
              canDownloadModels={canDownloadModels}
            />,
          ]
        : [];
    });
  return (
    <div className="page">
      <header className="setup__head">
        <h1>{t("setup.title")}</h1>
        {items.length > 0 ? (
          <Chip kind={readyCount === 8 ? "ok" : "warning"}>
            {t("setup.ready", { count: readyCount })}
          </Chip>
        ) : null}
      </header>
      {error ? <ActionErrorBanner {...error} /> : null}
      <AsyncContent
        state={status}
        onRetry={onRecheck}
        loadingLabel={t("setup.checking")}
        isEmpty={(s) => s.items.length === 0}
        empty={<EmptyState title={t("setup.emptyTitle")} description={t("setup.emptyBody")} />}
      >
        {(s) => (
          <>
            <div className="grid grid--2">
              <Card title={t("setup.card.vmic.title")} sub={t("setup.card.vmic.sub")}>
                <ul className="step-list">{itemRows(VIRTUAL_MIC_ROWS, 1, s.items)}</ul>
              </Card>
              <Card title={t("setup.card.models.title")} sub={t("setup.card.models.sub")}>
                <ul className="step-list">{itemRows(MODEL_ROWS, 5, s.items)}</ul>
              </Card>
            </div>
            <div className="grid grid--2">
              <PermissionsCard mic={s.items.find((i) => i.id === "mic")} />
              <Card title={t("setup.card.finish.title")} sub={t("setup.card.finish.sub")}>
                <div className="actions-row">
                  <Button onClick={onRecheck}>{t("setup.recheck")}</Button>
                  <PlayTestButton
                    items={s.items}
                    state={testPhrase}
                    meetingActive={meetingActive}
                    onPlay={onPlayTest}
                  />
                  <Button variant="primary" unavailable>
                    {t("setup.finish")}
                  </Button>
                </div>
              </Card>
            </div>
          </>
        )}
      </AsyncContent>
    </div>
  );
}
