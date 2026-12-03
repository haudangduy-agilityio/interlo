import { useId } from "react";
import { useT } from "../shared/i18n";
import { Button, Icon, KeyCap, Meter, useUnavailable } from "../shared/ui";
import { NAV_ITEMS, type NavItem } from "./screens";

/** What the Local-only card says about the setup. */
export type LocalSetupState = "ready" | "missing" | "checking" | "unknown";

export interface SidebarViewProps {
  active: NavItem["id"];
  onNavigate: (id: NavItem["id"]) => void;
  onOpenSettings: () => void;
  /** Setup items that are not ready, or null while the check loads or when it failed. */
  setupCount: number | null;
  /** Meetings the list holds, or null while the first read loads or when it failed. */
  meetingCount: number | null;
  setupState: LocalSetupState;
  meetingRunning: boolean;
  /** The page behind the settings sheet cannot be reached. */
  inert: boolean;
}

const SETUP_LINE = {
  ready: "shell.localReady",
  missing: "shell.localMissing",
  checking: "shell.localChecking",
  unknown: "shell.localUnknown",
} as const;

/** The chip of a nav item and the text that describes it to assistive technology. */
interface NavChip {
  kind: "count" | "live";
  count?: number;
  hint: string;
}

function NavButton({
  item,
  current,
  chip,
  onNavigate,
}: {
  item: NavItem;
  current: boolean;
  chip: NavChip | null;
  onNavigate: SidebarViewProps["onNavigate"];
}) {
  const t = useT();
  const hintId = useId();
  return (
    <>
      <button
        type="button"
        className="nav__item"
        aria-current={current ? "page" : undefined}
        aria-describedby={chip ? hintId : undefined}
        onClick={() => onNavigate(item.id)}
      >
        <Icon name={item.icon} size={17} />
        {t(item.labelKey)}
        {chip?.kind === "count" ? (
          <span className="chip" aria-hidden="true">
            {chip.count}
          </span>
        ) : null}
        {chip?.kind === "live" ? (
          <span className="chip chip--live" aria-hidden="true">
            <span className="dot dot--live" />
          </span>
        ) : null}
      </button>
      {chip ? (
        <span id={hintId} className="sr-only">
          {chip.hint}
        </span>
      ) : null}
    </>
  );
}

/** The sidebar of the demo: brand, search, navigation, the Local-only card and Settings. */
export function SidebarView(props: SidebarViewProps) {
  const t = useT();
  const search = useUnavailable();
  const meter = useUnavailable();
  const chipFor = (id: NavItem["id"]): NavChip | null => {
    if (id === "setup" && props.setupCount !== null && props.setupCount > 0)
      return {
        kind: "count",
        count: props.setupCount,
        hint: t("shell.setupBadge", { count: props.setupCount }),
      };
    if (id === "live" && props.meetingRunning) return { kind: "live", hint: t("shell.liveBadge") };
    if (id === "meetings" && props.meetingCount !== null && props.meetingCount > 0)
      return {
        kind: "count",
        count: props.meetingCount,
        hint:
          props.meetingCount === 1
            ? t("shell.meetingBadge")
            : t("shell.meetingsBadge", { count: props.meetingCount }),
      };
    return null;
  };
  return (
    <aside className="sb" inert={props.inert}>
      <div className="brand">
        <img src="/interlo-icon.svg" width={26} height={26} alt="" />
        Interlo
      </div>
      <button type="button" className="sb__search" {...search.attrs}>
        <span>{t("shell.search")}</span>
        <KeyCap size="sm">⌘K</KeyCap>
      </button>
      {search.hint}
      <nav className="nav" aria-label={t("nav.main")}>
        {NAV_ITEMS.map((item) => (
          <NavButton
            key={item.id}
            item={item}
            current={props.active === item.id}
            chip={chipFor(item.id)}
            onNavigate={props.onNavigate}
          />
        ))}
      </nav>
      <div className="sb__foot">
        <div className="localcard">
          <div className="localcard__title">
            <span className={props.meetingRunning ? "dot dot--live" : "dot"} aria-hidden="true" />
            {props.meetingRunning ? t("shell.meetingRunning") : t("shell.localOnly")}
          </div>
          <small>
            {props.meetingRunning ? t("shell.meetingRunningNote") : t(SETUP_LINE[props.setupState])}
          </small>
          <Meter label={t("shell.memory")} unavailable />
          {meter.hint}
          <span className="localcard__ram">{t("shell.modelsRam")}</span>
        </div>
        <Button onClick={props.onOpenSettings}>{t("nav.settings")}</Button>
      </div>
    </aside>
  );
}
