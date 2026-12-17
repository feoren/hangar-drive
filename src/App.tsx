// The root: loads the first snapshot, keeps it current from the backend's events, applies the
// language, keeps the tray in step and shows either the setup or the main window.

import { lazy, Suspense, useCallback, useEffect, useMemo, useRef, useState } from "react";

import { loadMockPanel } from "./backend";
import type { Backend, ExplorerRequest, HandoverNotice, Snapshot } from "./backend/types";
import { createI18n, detectLanguage, I18nContext, useT, type Language } from "./i18n";
import { HandoverNoticeDialog } from "./main/HandoverNoticeDialog";
import { MainWindow } from "./main/MainWindow";
import { NotesProvider } from "./notes/NotesContext";
import { SetupFlow } from "./setup/SetupFlow";
import { parseActionId, pauseUntil, trayModel } from "./tray/trayModel";
import {
  LanguageSettingContext,
  PreparationsContext,
  TrafficSettingContext,
  TrayStateContext,
  useBackendEvent,
  useComputedPreparations,
  useComputedTrayState,
} from "./ui/appContext";
import {
  BackendContext,
  IntentsContext,
  SnapshotContext,
  useBackend,
  useIntents,
} from "./ui/backendContext";
import { useIntentLayer } from "./ui/intents";
import { UpdatesProvider } from "./update/UpdatesContext";

// The mock panel exists only next to the mock backend; the production build never loads it.
const MockPanel = loadMockPanel ? lazy(loadMockPanel) : null;

export interface FocusRequest {
  readonly warningId: string | null;
  readonly at: number;
}

/** A link the OS handed over (`openLink`); `at` counts up so the same link twice is two requests. */
export interface IncomingLink {
  readonly link: string;
  readonly at: number;
}

/** A verb of the Explorer's context menu (`explorerRequest`); `at` counts up like a link's. */
export interface ExplorerArrival {
  readonly request: ExplorerRequest;
  readonly at: number;
}

/** A folder whose removed-device question should come to the front (`removedHeads` event). */
export interface HeadsRequest {
  readonly folderId: string;
  readonly at: number;
}

function systemLanguage(): Language {
  return detectLanguage(typeof navigator === "undefined" ? undefined : navigator.language);
}

export function App({ backend }: { readonly backend: Backend }) {
  const [raw, setSnapshot] = useState<Snapshot | null>(null);
  // What the person just asked for shows before the engine answers (ui/intents.ts).
  const { snapshot, intents } = useIntentLayer(raw);
  const [choice, setChoice] = useState<Language | "system">("system");
  const [showTraffic, setShowTraffic] = useState(true);
  const [link, setLink] = useState<IncomingLink | null>(null);
  const [heads, setHeads] = useState<HeadsRequest | null>(null);
  const [explorer, setExplorer] = useState<ExplorerArrival | null>(null);
  // Shown over the setup as over the main window: a device without an account learns from it
  // that it has to be set up first.
  const [handover, setHandover] = useState<HandoverNotice | null>(null);
  const language = choice === "system" ? systemLanguage() : choice;

  useEffect(() => {
    let current = true;
    // The root listens first, so events that arrive before the views exist are kept here.
    const stop = backend.subscribe((event) => {
      if (event.type === "snapshot") setSnapshot(event.snapshot);
      if (event.type === "openLink") {
        setLink((last) => ({ link: event.link, at: (last?.at ?? 0) + 1 }));
        backend.showWindow().catch(() => undefined);
      }
      if (event.type === "removedHeads") {
        setHeads((last) => ({ folderId: event.folderId, at: (last?.at ?? 0) + 1 }));
        backend.showWindow().catch(() => undefined);
      }
      if (event.type === "folderHandover") {
        setHandover(event.notice);
        backend.showWindow().catch(() => undefined);
      }
      if (event.type === "explorerRequest") {
        setExplorer((last) => ({ request: event.request, at: (last?.at ?? 0) + 1 }));
        backend.showWindow().catch(() => undefined);
      }
    });
    backend.getSnapshot().then(
      (first) => {
        if (current) setSnapshot((existing) => existing ?? first);
      },
      (error: unknown) => {
        console.error("Hangar Drive: first snapshot failed", error);
      },
    );
    backend.getSettings().then(
      (settings) => {
        if (!current) return;
        setChoice(settings.language);
        setShowTraffic(settings.showTraffic);
      },
      () => undefined,
    );
    return () => {
      current = false;
      stop();
    };
  }, [backend]);

  useEffect(() => {
    document.documentElement.lang = language;
  }, [language]);

  const i18n = useMemo(() => createI18n(language), [language]);
  const languageSetting = useMemo(
    () => ({
      choice,
      change: (next: Language | "system") => {
        setChoice(next);
        backend.setLanguage(next).catch((error: unknown) => {
          console.error("Hangar Drive: saving the language failed", error);
        });
      },
    }),
    [backend, choice],
  );
  const trafficSetting = useMemo(
    () => ({
      shown: showTraffic,
      change: (next: boolean) => {
        setShowTraffic(next);
        backend.setShowTraffic(next).catch((error: unknown) => {
          console.error("Hangar Drive: saving the traffic setting failed", error);
        });
      },
    }),
    [backend, showTraffic],
  );

  return (
    <BackendContext.Provider value={backend}>
      <IntentsContext.Provider value={intents}>
        <I18nContext.Provider value={i18n}>
          <LanguageSettingContext.Provider value={languageSetting}>
            <TrafficSettingContext.Provider value={trafficSetting}>
              <UpdatesProvider>
                {snapshot ? (
                  <SnapshotContext.Provider value={snapshot}>
                    <Shell
                      snapshot={snapshot}
                      language={language}
                      link={link}
                      heads={heads}
                      explorer={explorer}
                    />
                    {handover && (
                      <HandoverNoticeDialog
                        notice={handover}
                        onClose={() => {
                          setHandover(null);
                        }}
                      />
                    )}
                  </SnapshotContext.Provider>
                ) : (
                  <div className="app-loading" aria-busy="true" />
                )}
              </UpdatesProvider>
              {MockPanel && backend.kind === "mock" && (
                <Suspense fallback={null}>
                  <MockPanel />
                </Suspense>
              )}
            </TrafficSettingContext.Provider>
          </LanguageSettingContext.Provider>
        </I18nContext.Provider>
      </IntentsContext.Provider>
    </BackendContext.Provider>
  );
}

function Shell({
  snapshot,
  language,
  link,
  heads,
  explorer,
}: {
  readonly snapshot: Snapshot;
  readonly language: Language;
  readonly link: IncomingLink | null;
  readonly heads: HeadsRequest | null;
  readonly explorer: ExplorerArrival | null;
}) {
  const backend = useBackend();
  const intents = useIntents();
  const state = useComputedTrayState(snapshot);
  const preparations = useComputedPreparations(snapshot);
  const [focus, setFocus] = useState<FocusRequest>({ warningId: null, at: 0 });
  // Keeps the setup on screen for "All set" after the first folder came. Up to then the setup
  // state itself does (`setup: "folder"`), so a first folder that comes another way, handed over
  // by another program, ends the setup as the engine says.
  const [holdSetup, setHoldSetup] = useState(false);
  const t = useT();
  // "folder": the account exists, the setup's last step is still open (UX 4.2 step 3).
  const inSetup = snapshot.setup !== "done" || holdSetup;
  // A link belongs to the view that was on screen when it came: the setup reads it, a set-up
  // window says it is not needed here. Decided once, so finishing the setup does not replay it,
  // and spent once that view is gone, so a setup after "Reset this device" does not open the
  // door of the last setup's link again (nor a window after it its old notice).
  const [route, setRoute] = useState<{
    link: IncomingLink;
    to: "setup" | "main" | "spent";
  } | null>(null);
  if (link && link.at !== route?.link.at) setRoute({ link, to: inSetup ? "setup" : "main" });
  else if (route && route.to !== "spent" && (route.to === "setup") !== inSetup) {
    setRoute({ link: route.link, to: "spent" });
  }

  // The tray shows what the window computed (UX 6.1, 6.2). Most snapshots leave the model as it
  // was; only a changed one crosses to the shell, which redraws the native menu for it.
  const sentTray = useRef<string | null>(null);
  useEffect(() => {
    const model = trayModel(snapshot, state, t, language, Date.now());
    const key = JSON.stringify(model);
    if (key === sentTray.current) return;
    sentTray.current = key;
    backend.updateTray(model).catch(() => {
      // Sent again with the next snapshot.
      if (sentTray.current === key) sentTray.current = null;
    });
  }, [backend, snapshot, state, t, language]);

  const showProblem = useCallback(
    (warningId: string | null) => {
      setFocus({ warningId, at: Date.now() });
      backend.showWindow().catch(() => undefined);
    },
    [backend],
  );

  useBackendEvent((event) => {
    if (event.type === "focusWarning") showProblem(event.warningId);
    if (event.type !== "trayAction") return;
    const action = parseActionId(event.actionId);
    if (!action) return;
    const done = (promise: Promise<void>) => {
      promise.catch((error: unknown) => {
        console.error("Hangar Drive: tray action failed", error);
      });
    };
    switch (action.kind) {
      case "showProblem":
        showProblem(null);
        break;
      case "openFolder":
        done(backend.openFolder(action.folderId));
        break;
      case "openApp":
        done(backend.showWindow());
        break;
      // The tray and the window show the new state at once; a failure takes it back.
      case "pause":
        done(
          intents.run({ kind: "pause", until: pauseUntil(action.duration, Date.now()) }, () =>
            backend.pause(action.duration),
          ),
        );
        break;
      case "resume":
        done(intents.run({ kind: "resume" }, () => backend.resume()));
        break;
      case "quit":
        done(backend.quit());
        break;
    }
  });

  return (
    <TrayStateContext.Provider value={state}>
      {inSetup ? (
        <SetupFlow
          link={route?.to === "setup" ? route.link : null}
          held={holdSetup}
          onHold={setHoldSetup}
          onFinished={() => {
            setHoldSetup(false);
          }}
        />
      ) : (
        <PreparationsContext.Provider value={preparations}>
          <NotesProvider>
            <MainWindow
              focus={focus}
              link={route?.to === "main" ? route.link : null}
              heads={heads}
              explorer={explorer}
            />
          </NotesProvider>
        </PreparationsContext.Provider>
      )}
    </TrayStateContext.Provider>
  );
}
