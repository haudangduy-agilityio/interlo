import { surfaceHref } from "./screens";
import { useNow } from "../shared/clock";
import { formatClock } from "../shared/format";
import { useT } from "../shared/i18n";
import type { MeetingMode } from "../ipc/types";
import { Button, Icon, useUnavailable } from "../shared/ui";
import { StartSplit } from "./StartSplit";

export interface TopBarViewProps {
  /** A meeting runs, or is being stopped. */
  running: boolean;
  /** A stop request is running. */
  stopping: boolean;
  /** A start request is waiting. */
  starting: boolean;
  /** When the running meeting started, on the shell's clock. Null while it is starting. */
  startedAtMs: number | null;
  /** Both directions are muted: the Live chip says so. */
  paused: boolean;
  /** The meeting detail page is open: show the way back to the Meetings list. */
  backToMeetings: boolean;
  onBack: () => void;
  onStart: (mode?: MeetingMode) => void;
  onReviewSetup: () => void;
  onStop: () => void;
  onGoLive: () => void;
}

/**
 * The time since the meeting started. It lives in its own component so the one-second tick
 * re-renders this text only, and the clock is released when the chip leaves the screen. The
 * digits are hidden from assistive technology, so they are not announced each second.
 */
function LiveClock({ startedAtMs }: { startedAtMs: number }) {
  const now = useNow();
  return (
    <span className="topbar__clock" aria-hidden="true">
      {" · "}
      {formatClock((now - startedAtMs) / 1000)}
    </span>
  );
}

/** The top bar of the demo: language pair, Start or Live and Stop, compact window. */
export function TopBarView(props: TopBarViewProps) {
  const t = useT();
  const pair = useUnavailable();
  const swap = useUnavailable();
  const theme = useUnavailable();
  return (
    <div className="top" role="toolbar" aria-label={t("topbar.label")}>
      {props.backToMeetings ? (
        <button
          type="button"
          className="chip"
          aria-label={t("topbar.backToMeetings")}
          onClick={props.onBack}
        >
          <Icon name="back" size={14} />
          {t("nav.meetings")}
        </button>
      ) : null}
      <div className="pair">
        <button type="button" className="pair__btn" aria-label={t("topbar.pair")} {...pair.attrs}>
          <span>
            <small>{t("topbar.speaks")}</small>
            <b>{t("topbar.vietnamese")}</b>
          </span>
          <span>
            <small>{t("topbar.hears")}</small>
            <b>{t("topbar.english")}</b>
          </span>
        </button>
        {pair.hint}
        <button type="button" className="iconbtn" aria-label={t("topbar.swap")} {...swap.attrs}>
          <Icon name="swap" size={16} />
        </button>
        {swap.hint}
      </div>
      <div className="top__grow" />
      {props.running ? (
        <>
          <button type="button" className="chip chip--live" onClick={props.onGoLive}>
            <span className="dot dot--live" aria-hidden="true" />
            {t("topbar.live")}
            {props.startedAtMs !== null ? <LiveClock startedAtMs={props.startedAtMs} /> : null}
            {props.paused ? (
              <span>
                <span aria-hidden="true">{" ·"}</span> {t("topbar.paused")}
              </span>
            ) : null}
          </button>
          <Button variant="danger" disabled={props.stopping} onClick={props.onStop}>
            <Icon name="stop" size={14} />
            {props.stopping ? t("live.stopping") : t("topbar.stop")}
          </Button>
        </>
      ) : (
        <StartSplit
          onStart={props.onStart}
          onReviewSetup={props.onReviewSetup}
          busy={props.starting}
        />
      )}
      <a className="iconbtn" href={surfaceHref("compact-panel")} aria-label={t("topbar.compact")}>
        <Icon name="panel" size={17} />
      </a>
      <span className="iconwrap">
        <button type="button" className="iconbtn" aria-label={t("topbar.theme")} {...theme.attrs}>
          <Icon name="sliders" size={17} />
        </button>
        {theme.hint}
      </span>
    </div>
  );
}
