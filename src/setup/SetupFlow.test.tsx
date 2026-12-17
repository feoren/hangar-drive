// @vitest-environment happy-dom

import { act } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { BackendError } from "../backend/errors";
import { MOCK_INPUTS, MockBackend } from "../backend/mock/mockBackend";
import { TauriBackend } from "../backend/tauri/tauriBackend";
import {
  all,
  button,
  cleanup,
  click,
  field,
  flush,
  maybeButton,
  renderApp,
  renderWith,
  text,
  type,
} from "../test/harness";
import { pinClock } from "../test/clock";
import { ARM_DELAY_MS } from "../ui/parts";

// Relative times ("vor 1 Std.", "Heute") come from fixtures placed relative to now.
pinClock();

afterEach(() => {
  cleanup();
});

async function wait(ms: number): Promise<void> {
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, ms));
  });
  await flush();
}

function heading(): string {
  return document.querySelector("h1")?.textContent ?? "";
}

describe("welcome", () => {
  it("offers three doors, the recovery one quiet", async () => {
    await renderApp("setup");
    expect(heading()).toBe("Willkommen bei Hangar Drive");
    expect(button("Mit Einladungslink starten").className).toContain("primary");
    expect(button("Ich nutze Hangar Drive schon auf einem anderen Gerät").className).toContain(
      "secondary",
    );
    expect(button("Ich habe nur noch meinen Schlüssel").className).toContain("link-button");
  });
});

describe("new account", () => {
  it("runs through the three steps into the main window", async () => {
    const { mock } = await renderApp("setup");
    await click("Mit Einladungslink starten");
    expect(text()).toContain("Schritt 1 von 3");
    expect(button("Weiter").getAttribute("aria-disabled")).toBe("true");

    await click("Einfügen");
    await wait(400);
    expect(text()).toContain("Verbunden mit drive.example.org");
    await click("Weiter");

    expect(heading()).toBe("Dein Schlüssel");
    const groups = all(".code-group").map((group) => group.textContent);
    expect(groups).toHaveLength(8);
    expect(all(".code-group")[0]?.getAttribute("aria-label")).toMatch(/^Gruppe 1: D \w \w \w$/);
    await click("Kopieren");
    expect(text()).toContain("Kopiert. Er wird nach 1 Minute aus der Zwischenablage entfernt.");
    // A place that is refused does not count as saved.
    mock.controls.save = "inSync";
    await click("Schlüssel speichern");
    expect(text()).toContain("Speichere den Schlüssel nicht in einem synchronisierten Ordner");
    expect(maybeButton("Weiter")).toBeUndefined();
    mock.controls.save = "inCloud";
    await click("Anderen Ort wählen");
    expect(text()).toContain("Dieser Ordner wird mit einer Cloud synchronisiert.");
    expect(text()).toContain("zum Beispiel in „Downloads“ oder auf einem USB-Stick.");
    mock.controls.save = "cancel";
    await click("Anderen Ort wählen");
    expect(text()).not.toContain("Dieser Ordner wird mit einer Cloud synchronisiert.");
    // Copied only, the key is not kept: there is no way on.
    expect(maybeButton("Weiter")).toBeUndefined();
    expect(maybeButton("Ich habe ihn gedruckt")).toBeUndefined();
    await click("Drucken");
    expect(mock.calls).toContain("printRecoverySheet");

    // Printed: the person types one group back.
    expect(maybeButton("Weiter")).toBeUndefined();
    await click("Ich habe ihn gedruckt");
    const match = /Tippe die (\d)\. Gruppe/.exec(text());
    const index = Number(match?.[1]);
    expect(index).toBeGreaterThan(1);
    // A whole group is checked as soon as it is typed; the button stays for a shorter input.
    await type(field(`Gruppe ${String(index)}`), "zzzz");
    expect(text()).toContain("Das passt nicht.");
    expect(heading()).toBe("Kurz prüfen");
    await click("Schlüssel noch mal ansehen");
    expect(heading()).toBe("Dein Schlüssel");
    await click("Ich habe ihn gedruckt");
    await type(field(`Gruppe ${String(index)}`), ` ${(groups[index - 1] ?? "").toLowerCase()} `);

    expect(heading()).toBe("Wo sollen deine Dateien liegen?");
    expect(text()).toContain("C:\\Users\\Alex\\Hangar Drive");
    await click("Fertig");
    expect(heading()).toBe("Alles bereit");
    expect(text()).toContain("Zieh das Symbol in die Taskleiste");
    await click("Ordner öffnen");
    expect(mock.calls).toContain("openFolder:default");
    expect(heading()).toBe("Alles aktuell");
  });

  it("goes on by itself once the key is saved as a file", async () => {
    const { mock } = await renderApp("setup");
    await click("Mit Einladungslink starten");
    await click("Einfügen");
    await wait(400);
    await click("Weiter");
    expect(button("Schlüssel speichern").className).toContain("primary");
    const confirm = vi.spyOn(mock, "confirmRecoveryGroup");
    const groups = all(".code-group").map((group) => group.textContent);
    await click("Schlüssel speichern");
    expect(groups).toContain(confirm.mock.calls[0]?.[0]);
    expect(heading()).toBe("Wo sollen deine Dateien liegen?");
  });

  it("keeps the saved key and offers the next step again when the server does not answer", async () => {
    const { mock } = await renderApp("setup");
    await click("Mit Einladungslink starten");
    await click("Einfügen");
    await wait(400);
    await click("Weiter");
    vi.spyOn(mock, "confirmRecoveryGroup").mockRejectedValueOnce(new Error("no answer"));
    await click("Schlüssel speichern");
    expect(heading()).toBe("Dein Schlüssel");
    expect(text()).toContain("Gespeichert: C:\\Users\\Alex\\Documents");
    await click("Weiter");
    expect(heading()).toBe("Wo sollen deine Dateien liegen?");
    expect(mock.calls.filter((call) => call === "saveRecoveryFile")).toHaveLength(1);
  });

  it.each([
    ["kein Link", "Das ist kein Einladungslink."],
    ["https://drive.example.org/join#used", "Diese Einladung wurde schon benutzt."],
    ["https://drive.example.org/join#expired", "Diese Einladung ist abgelaufen."],
    ["http://drive.example.org/join#x", "Bitte den Betreiber deines Servers, https einzurichten."],
  ])("explains a bad invite %s while typing", async (link, message) => {
    await renderApp("setup");
    await click("Mit Einladungslink starten");
    await type(field("Einladungslink"), link);
    await wait(400);
    expect(text()).toContain(message);
    expect(button("Weiter").getAttribute("aria-disabled")).toBe("true");
  });

  // The shell only hands over a link or code of the app (security review L2); anything else
  // arrives as "", like an empty clipboard.
  it.each([
    ["empty", ""],
    ["other text", "Einkaufsliste: Milch, Brot"],
  ])("says calmly that there is no link on the clipboard: %s", async (_, clipboard) => {
    const { mock } = await renderApp("setup");
    mock.controls.clipboard = clipboard;
    await click("Mit Einladungslink starten");
    await click("Einfügen");
    expect(text()).toContain("In der Zwischenablage ist kein Link von Hangar Drive.");
    expect(field("Einladungslink").value).toBe("");
    expect(all(".error-text").every((element) => element.textContent === "")).toBe(true);
  });

  it("goes back from step 2 to step 1", async () => {
    await renderApp("setup");
    await click("Mit Einladungslink starten");
    await click("Einfügen");
    await wait(400);
    await click("Weiter");
    await click("Zurück");
    expect(heading()).toBe("Mit deinem Server verbinden");
    expect(field("Einladungslink").value).toBe(MOCK_INPUTS.invite);
  });
});

describe("folder step", () => {
  async function reachFolderStep() {
    const harness = await renderApp("setup");
    await click("Mit Einladungslink starten");
    await click("Einfügen");
    await wait(400);
    await click("Weiter");
    const groups = all(".code-group").map((group) => group.textContent);
    await click("Drucken");
    await click("Ich habe ihn gedruckt");
    const index = Number(/Tippe die (\d)\./.exec(text())?.[1]);
    await type(field(`Gruppe ${String(index)}`), groups[index - 1] ?? "");
    return harness;
  }

  it.each([
    ["network", "Netzlaufwerke gehen nicht."],
    ["root", "Ein ganzes Laufwerk geht nicht."],
    ["system", "Dieser Ordner gehört zum System."],
    ["nested", "Dieser Ordner liegt in „Hangar Drive“ oder enthält ihn."],
    ["noAccess", "Hangar Drive darf in diesen Ordner nicht schreiben."],
  ] as const)("refuses a %s folder with a reason", async (reason, message) => {
    const { mock } = await reachFolderStep();
    mock.controls.pick = reason;
    await click("Ändern");
    expect(text()).toContain(message);
  });

  it("says that existing files will be uploaded", async () => {
    const { mock } = await reachFolderStep();
    mock.controls.pick = "existing";
    await click("Ändern");
    expect(text()).toContain("Der Ordner enthält schon 214 Dateien, die hochgeladen werden.");
    await click("Fertig");
    expect(mock.calls).toContain("finishSetup");
  });

  // Security review 2026-12-03: a first folder that holds files (the default place after a
  // reset) is uploaded only after the shell's native question; "no" keeps the step.
  it("stays in the step when the native question about existing files gets a no", async () => {
    const { mock } = await reachFolderStep();
    mock.controls.localFiles = 12;
    mock.controls.nativeConfirm = "no";
    await click("Fertig");
    expect(mock.calls).toContain("finishSetup");
    expect(heading()).toBe("Wo sollen deine Dateien liegen?");
    expect(text()).not.toContain("Alles bereit");
    mock.controls.nativeConfirm = "yes";
    await click("Fertig");
    expect(heading()).toBe("Alles bereit");
  });

  // The engine creates the account with the confirmed group, so the snapshot says the account
  // exists before the folder is chosen ("folder"); the window stays in the setup for step 3.
  it("stays in step 3 after the group check made the account", async () => {
    const { mock } = await reachFolderStep();
    expect((await mock.getSnapshot()).setup).toBe("folder");
    await flush();
    expect(heading()).toBe("Wo sollen deine Dateien liegen?");
    expect(text()).toContain("Schritt 3 von 3");
  });

  // After a reload or a restart in step 3 the account exists and no folder is there yet: the
  // window opens right at the folder step, and its native question still guards the upload.
  it("opens a fresh window right at the folder step while the first folder is open", async () => {
    const { mock } = await reachFolderStep();
    cleanup();
    await renderWith(mock);
    expect(heading()).toBe("Wo sollen deine Dateien liegen?");
    expect(text()).toContain("Schritt 3 von 3");
    expect(maybeButton("Zurück")).toBeUndefined();
    mock.controls.localFiles = 12;
    mock.controls.nativeConfirm = "no";
    await click("Fertig");
    expect(heading()).toBe("Wo sollen deine Dateien liegen?");
    mock.controls.nativeConfirm = "yes";
    await click("Fertig");
    expect(heading()).toBe("Alles bereit");
    expect((await mock.getSnapshot()).setup).toBe("done");
  });

  // The engine ends the step with the first folder this device adds, whichever way: a folder
  // another program handed over (ADR 0004) while step 3 is open takes the window to the main
  // view, instead of a step 3 that would add a second folder; also after a "no" to "Fertig".
  it("leaves step 3 when the first folder came another way", async () => {
    const { mock } = await reachFolderStep();
    mock.controls.localFiles = 12;
    mock.controls.nativeConfirm = "no";
    await click("Fertig");
    expect(text()).toContain("Schritt 3 von 3");
    const picked = await mock.pickFolder({ kind: "new" });
    if (picked.kind !== "picked") throw new Error("expected a place");
    await act(async () => {
      await mock.addFolder(picked.token);
    });
    await flush();
    expect((await mock.getSnapshot()).setup).toBe("done");
    expect(text()).not.toContain("Schritt 3 von 3");
    expect(text()).toContain("Projekte 2027");
  });

  // The dev server's scenario for that state (a reload of the mock starts from its scenario).
  it("opens the scenario of a restarted setup at the folder step", async () => {
    await renderApp("setupFolder");
    expect(heading()).toBe("Wo sollen deine Dateien liegen?");
    expect(text()).toContain("Schritt 3 von 3");
    expect(maybeButton("Zurück")).toBeUndefined();
  });
});

describe("additional device", () => {
  /** From the welcome screen through the server question (N2) up to the waiting screen. */
  async function pastServerQuestion(link: string = MOCK_INPUTS.pair, timeScale = 0.04) {
    const harness = await renderApp("setup", { timeScale });
    harness.mock.controls.clipboard = link;
    await click("Ich nutze Hangar Drive schon auf einem anderen Gerät");
    await click("Einfügen");
    expect(heading()).toBe("Mit diesem Server verbinden?");
    await wait(ARM_DELAY_MS + 50);
    await click("Verbinden");
    return harness;
  }

  it("asks before connecting: server in punycode, account, connect held back", async () => {
    const { mock } = await renderApp("setup");
    mock.controls.clipboard = MOCK_INPUTS.pairIdn;
    await click("Ich nutze Hangar Drive schon auf einem anderen Gerät");
    await click("Einfügen");
    expect(heading()).toBe("Mit diesem Server verbinden?");
    expect(text()).toContain("xn--drve-6pa.example.org");
    expect(text()).toContain("3f9a 12c0 8b7e 44d1 a0b2 c3d4 e5f6 0718");
    expect(document.activeElement?.textContent).toBe("Zurück");
    expect(button("Verbinden").getAttribute("aria-disabled")).toBe("true");
    await click("Verbinden");
    expect(mock.calls).not.toContain("startPairing");
    await wait(ARM_DELAY_MS + 50);
    expect(button("Verbinden").getAttribute("aria-disabled")).toBe("false");
    await click("Verbinden");
    expect(mock.calls).toContain("startPairing");
  });

  it("goes back from the server question without sending anything", async () => {
    const { mock } = await renderApp("setup");
    mock.controls.clipboard = MOCK_INPUTS.pair;
    await click("Ich nutze Hangar Drive schon auf einem anderen Gerät");
    await click("Einfügen");
    await click("Zurück");
    expect(heading()).toBe("Mit deinem anderen Gerät koppeln");
    expect(mock.calls).not.toContain("startPairing");
  });

  it("warns calmly when the pairing link pins a server", async () => {
    const { mock } = await renderApp("setup");
    mock.controls.clipboard = MOCK_INPUTS.pairPinned;
    await click("Ich nutze Hangar Drive schon auf einem anderen Gerät");
    await click("Einfügen");
    expect(text()).toContain("Dieser Server weist sich nicht über eine öffentliche Stelle aus.");
    expect(document.querySelector(".notice")?.getAttribute("role")).toBe("note");
  });

  it("pairs with a link, shows the account's devices and chooses the folders", async () => {
    const { mock } = await pastServerQuestion();
    expect(text()).toContain("Bestätige jetzt auf deinem anderen Gerät.");
    expect(button("Zahlen anzeigen")).toBeTruthy();
    await wait(1100);
    expect(heading()).toBe("Das sind deine Geräte?");
    expect(text()).toContain("Büro-PC");
    await click("Ja, das sind meine");
    expect(heading()).toBe("Welche Ordner sollen auf dieses Gerät?");
    expect(text()).toContain("Auf diesem Computer sind 120 GB frei.");
    const boxes = all('.choice-list input[type="checkbox"]');
    expect(boxes.every((box) => box instanceof HTMLInputElement && box.checked)).toBe(true);
    await click("Fertig");
    await wait(200);
    expect(mock.calls).toContain("joinFolders");
    expect(heading()).toBe("Alles aktuell");
  });

  // The engine stores the joined account before it reports the pairing: the snapshot already
  // says "done" while the devices check (N2) and the folders are still to come. The setup has to
  // stay on screen for both instead of switching to the main window.
  it("stays in the setup after the account came into being at the pairing", async () => {
    const { mock } = await pastServerQuestion();
    await wait(1100);
    expect((await mock.getSnapshot()).setup).toBe("done");
    expect(heading()).toBe("Das sind deine Geräte?");
    await click("Ja, das sind meine");
    expect(heading()).toBe("Welche Ordner sollen auf dieses Gerät?");
  });

  it("disconnects again when the devices are strangers", async () => {
    const { mock } = await pastServerQuestion(MOCK_INPUTS.pairStranger);
    await wait(1100);
    expect(heading()).toBe("Das sind deine Geräte?");
    expect(text()).toContain("DESKTOP-7Q2KF0M");
    await click("Nein, abbrechen");
    expect(mock.calls).toContain("disconnectThisDevice");
    expect(mock.calls).not.toContain("joinFolders");
    expect(heading()).toBe("Mit deinem anderen Gerät koppeln");
    expect(text()).toContain("Abgebrochen. Dieses Gerät ist wieder getrennt");
  });

  it("disconnects for real on the Tauri path when the devices are strangers", async () => {
    // The window on the real bridge: every command goes through `invoke` by its snake_case name
    // and comes back through the decoders, answered by the mock as the shell would.
    const mock = new MockBackend({ scenario: "setup", timeScale: 0.04 });
    await mock.setLanguage("de");
    mock.controls.clipboard = MOCK_INPUTS.pairStranger;
    const invoked: string[] = [];
    const json = (value: unknown): unknown => JSON.parse(JSON.stringify(value ?? null));
    const text = (value: unknown): string => (typeof value === "string" ? value : "");
    const routes: Record<string, (args: Record<string, unknown>) => Promise<unknown>> = {
      get_snapshot: () => mock.getSnapshot(),
      get_settings: () => mock.getSettings(),
      update_tray: () => Promise.resolve(null),
      read_clipboard_text: () => mock.readClipboardText(),
      inspect_link: (args) => mock.inspectLink(text(args.link)),
      default_device_name: () => mock.defaultDeviceName(),
      start_pairing: (args) => {
        const input = args.input;
        const link =
          typeof input === "object" && input !== null && "link" in input ? text(input.link) : "";
        return mock.startPairing({ kind: "link", link }, text(args.deviceName));
      },
      list_devices: () => mock.listDevices(),
      disconnect_this_device: () => mock.disconnectThisDevice(),
    };
    const tauri = new TauriBackend(
      async (command, args) => {
        invoked.push(command);
        const route = routes[command];
        if (!route) throw new Error(`command ${command} not found`);
        return json(await route(args ?? {}));
      },
      (_channel, handler) =>
        Promise.resolve(
          mock.subscribe((event) => {
            handler(json(event));
          }),
        ),
    );
    await renderWith(tauri);
    await click("Ich nutze Hangar Drive schon auf einem anderen Gerät");
    await click("Einfügen");
    expect(heading()).toBe("Mit diesem Server verbinden?");
    await wait(ARM_DELAY_MS + 50);
    await click("Verbinden");
    await wait(1100);
    expect(heading()).toBe("Das sind deine Geräte?");
    expect(invoked).not.toContain("disconnect_this_device");
    await click("Nein, abbrechen");
    expect(invoked).toContain("disconnect_this_device");
    expect(invoked).not.toContain("join_folders");
    expect(heading()).toBe("Mit deinem anderen Gerät koppeln");
    expect(document.body.textContent).toContain("Abgebrochen. Dieses Gerät ist wieder getrennt");
  });

  it("shows the numbers at once on the typed path", async () => {
    // At full time scale the pairing result comes 2500 ms after the start, so the numbers stay
    // while the test reads them, also on a loaded machine (at 0.04 they lasted only 100 ms).
    const { mock } = await renderApp("setup", { timeScale: 1 });
    await click("Ich nutze Hangar Drive schon auf einem anderen Gerät");
    await click("Kein Kopieren möglich? Code abtippen");
    await type(field("Serveradresse"), "drive.example.org");
    await type(field("Kopplungscode"), "7kq2 mx9h trw8 czb3 nf6j aq1v e5");
    await click("Koppeln");
    expect(text()).toContain("Dort steht dieselbe Zahlenreihe:");
    expect(all(".number-group")).toHaveLength(6);
    // No result of this pairing reaches a later test.
    await mock.cancelPairing();
  });

  it("explains a typed text that is not a pairing link", async () => {
    const { mock } = await renderApp("setup");
    await click("Ich nutze Hangar Drive schon auf einem anderen Gerät");
    await type(field("Kopplungslink"), "nope");
    await click("Koppeln");
    expect(text()).toContain("Das ist kein Kopplungslink.");
    expect(mock.calls).not.toContain("startPairing");
  });

  it.each([["hangar-drive://pair#damaged", "Der Link ist unvollständig."]])(
    "explains a link it cannot read: %s",
    async (link, message) => {
      const { mock } = await renderApp("setup");
      mock.controls.clipboard = link;
      await click("Ich nutze Hangar Drive schon auf einem anderen Gerät");
      await click("Einfügen");
      expect(text()).toContain(message);
      expect(mock.calls).not.toContain("startPairing");
    },
  );

  it.each([
    ["hangar-drive://pair#expired", "Dieser Code ist abgelaufen oder wurde schon benutzt."],
    ["hangar-drive://pair#toomany", "Zu viele Versuche."],
    ["hangar-drive://pair#declined", "Das andere Gerät hat abgelehnt."],
    ["hangar-drive://pair#other", "Dieser Code gehört zu einem anderen Konto."],
  ])("explains a failed pairing with %s", async (link, message) => {
    await pastServerQuestion(link);
    await wait(150);
    expect(text()).toContain(message);
  });

  it("names a link of another kind and switches to its flow", async () => {
    const { mock } = await renderApp("setup");
    mock.controls.clipboard = MOCK_INPUTS.invite;
    await click("Ich nutze Hangar Drive schon auf einem anderen Gerät");
    await click("Einfügen");
    expect(text()).toContain("Das ist ein Einladungslink.");
    expect(button("Koppeln").getAttribute("aria-disabled")).toBe("true");
    expect(mock.calls).not.toContain("inspectLink");
    await click("Neues Konto einrichten");
    expect(heading()).toBe("Mit deinem Server verbinden");
    expect(field("Einladungslink").value).toBe(MOCK_INPUTS.invite);
    await wait(400);
    expect(text()).toContain("Verbunden mit drive.example.org");
  });

  // Security review H1: places that hold files are asked about natively by the shell; "Choose
  // another folder" there opens the picker for that folder, and "Done" tries again.
  it("warns when the folders do not fit and joins full places after the native question", async () => {
    const { mock } = await pastServerQuestion(MOCK_INPUTS.pair, 0);
    mock.controls.localFiles = 3;
    await wait(1100);
    await click("Ja, das sind meine");
    await wait(100);
    expect(text()).toContain("Auf diesem Computer sind 120 GB frei.");
    expect(text()).toContain("Hangar Drive\\Fotos");
    mock.controls.nativeConfirm = "no";
    mock.controls.pick = "cancel";
    await click("Fertig");
    expect(mock.calls).toContain("joinFolders");
    expect(mock.calls).toContain("pickFolder");
    expect(text()).toContain("Welche Ordner sollen auf dieses Gerät?");
    mock.controls.nativeConfirm = "yes";
    await click("Fertig");
    expect(text()).not.toContain("Welche Ordner sollen auf dieses Gerät?");
  });

  it("cannot finish without a folder", async () => {
    await pastServerQuestion();
    await wait(1100);
    await click("Ja, das sind meine");
    for (const box of all('.choice-list input[type="checkbox"]')) await click(box);
    expect(text()).toContain("Wähle mindestens einen Ordner.");
    expect(button("Fertig").getAttribute("aria-disabled")).toBe("true");
  });
});

describe("invite with a pin (N3)", () => {
  it("warns calmly that the server is trusted without a public certificate", async () => {
    const { mock } = await renderApp("setup");
    mock.controls.clipboard = MOCK_INPUTS.invitePinned;
    await click("Mit Einladungslink starten");
    await click("Einfügen");
    await wait(400);
    expect(text()).toContain("Privat eingerichteter Server");
    expect(text()).toContain("Nimm den Link nur an, wenn er direkt vom Betreiber");
    expect(button("Weiter").getAttribute("aria-disabled")).toBe("false");
  });

  it("shows no warning for a server with a public certificate", async () => {
    await renderApp("setup");
    await click("Mit Einladungslink starten");
    await click("Einfügen");
    await wait(400);
    expect(document.querySelector(".notice")).toBeNull();
  });

  it("reads the deep link form of an invite", async () => {
    const { mock } = await renderApp("setup");
    mock.controls.clipboard = MOCK_INPUTS.inviteDeep;
    await click("Mit Einladungslink starten");
    await click("Einfügen");
    await wait(400);
    expect(text()).toContain("Verbunden mit drive.example.org");
  });

  it("does not send a pairing link to the server as an invite", async () => {
    const { mock } = await renderApp("setup");
    mock.controls.clipboard = MOCK_INPUTS.pair;
    await click("Mit Einladungslink starten");
    await click("Einfügen");
    await wait(400);
    expect(text()).toContain("Das ist ein Kopplungslink von einem deiner Geräte.");
    expect(mock.calls).not.toContain("checkInvite");
    await click("Stattdessen koppeln");
    expect(heading()).toBe("Mit diesem Server verbinden?");
  });
});

describe("links from the OS", () => {
  it.each([
    ["deepLinkInvite", "Mit deinem Server verbinden"],
    ["deepLinkPair", "Mit diesem Server verbinden?"],
    ["deepLinkRecover", "Dateien zurückholen"],
  ] as const)("open the right door: %s", async (scenario, title) => {
    const { mock } = await renderApp(scenario);
    await wait(400);
    expect(heading()).toBe(title);
    expect(mock.calls).toContain("showWindow");
    expect(mock.calls).not.toContain("startPairing");
  });

  it("fills in an invite that arrives while the welcome screen is open", async () => {
    const { mock } = await renderApp("setup");
    act(() => {
      mock.openLink(MOCK_INPUTS.inviteDeep);
    });
    await wait(400);
    expect(heading()).toBe("Mit deinem Server verbinden");
    expect(text()).toContain("Verbunden mit drive.example.org");
  });
});

describe("getting the files back", () => {
  /** Whether each old device in the list is chosen for removal. */
  function checked(): boolean[] {
    return all('.choice-list input[type="checkbox"]').map(
      (box) => box instanceof HTMLInputElement && box.checked,
    );
  }

  const KEY = "d7kq-m2xp-9h4t-rw8c-zb3n-f6ja-q1ve-k5sy";
  const REST = " M2XP 9H4T RW8C ZB3N F6JA Q1VE K5SY";
  const SERVER = "drive.example.org";
  /** A file as versions up to 0.3.1 wrote it, the link in groups of four. */
  const OLD_FILE = [
    "Hangar Drive: Wiederherstellungsblatt",
    "",
    `Wiederherstellungscode: D7KQ${REST}`,
    "Server: https://drive.example.org/",
    "Server-Kennung: 5e5e 5e5e 5e5e 5e5e 5e5e 5e5e 5e5e 5e5e",
    "Link zum Einfügen: hangar-drive://recover# AQ3f 9a12 c0sh eet",
    "Erstellt am: 3. März 2026",
    "",
    "Mit diesem Code holst du deine Dateien zurück.",
  ].join("\r\n");

  async function open(scenario: "setup" | "recoveryPending" = "setup") {
    const harness = await renderApp(scenario);
    await click(
      scenario === "setup" ? "Ich habe nur noch meinen Schlüssel" : "Schlüssel erneut eingeben",
    );
    return harness;
  }

  async function enter(key = KEY, server = SERVER) {
    const harness = await open();
    await type(field("Adresse deines Servers"), server);
    await type(field("Schlüssel"), key);
    return harness;
  }

  /** Enters, says no to the native question and so reaches the list of old devices. */
  async function reachList(key = KEY) {
    const harness = await enter(key);
    harness.mock.controls.nativeConfirm = "no";
    await click("Dateien zurückholen");
    expect(heading()).toBe("Alte Geräte entfernen");
    harness.mock.controls.nativeConfirm = "yes";
    harness.mock.calls.length = 0;
    return harness;
  }

  async function paste(target: HTMLElement, content: string): Promise<boolean> {
    const event = new Event("paste", { bubbles: true, cancelable: true });
    Object.defineProperty(event, "clipboardData", { value: { getData: () => content } });
    act(() => {
      target.dispatchEvent(event);
    });
    await flush();
    return event.defaultPrevented;
  }

  async function chooseFile(content: string | File): Promise<void> {
    const input = document.querySelector<HTMLInputElement>('input[type="file"]');
    if (!input) throw new Error("no file input");
    const file = typeof content === "string" ? new File([content], "key.txt") : content;
    Object.defineProperty(input, "files", { value: [file], configurable: true });
    act(() => {
      input.dispatchEvent(new Event("change", { bubbles: true }));
    });
    await flush(8);
  }

  async function drag(kind: "dragover" | "drop", files: readonly File[]): Promise<boolean> {
    const event = new Event(kind, { bubbles: true, cancelable: true });
    Object.defineProperty(event, "dataTransfer", {
      value: { types: files.length > 0 ? ["Files"] : ["text/plain"], files, dropEffect: "none" },
    });
    act(() => {
      document.body.dispatchEvent(event);
    });
    await flush(8);
    return event.defaultPrevented;
  }

  it("needs the server address and the key, then goes on to the new key by itself", async () => {
    const { mock } = await enter();
    const recover = vi.spyOn(mock, "recoverWithKey");
    const finish = vi.spyOn(mock, "finishRecoveryCleanup");
    expect(heading()).toBe("Dateien zurückholen");
    expect(text()).toContain("Schritt 1 von 3");
    expect(text()).toContain(
      "Deine alten Geräte werden dabei entfernt. Der alte Schlüssel gilt danach nicht mehr, du bekommst einen neuen.",
    );
    expect(text()).toContain("D7KQ M2XP 9H4T");
    // The name of this device is not asked for.
    expect(all(".setup input:not([hidden])")).toHaveLength(2);
    await click("Dateien zurückholen");
    expect(recover).toHaveBeenCalledWith(
      SERVER,
      "D7KQM2XP9H4TRW8CZB3NF6JAQ1VEK5SY",
      "Arbeitslaptop",
    );
    expect(mock.calls).not.toContain("recoverAccount");
    // Every old device goes; the only question is the native one.
    expect(finish.mock.calls).toEqual([[(await mock.recoveryDevices()).map(({ id }) => id)]]);
    // The account exists now (the snapshot says so), and the setup stays for the new key.
    expect((await mock.getSnapshot()).setup).toBe("done");
    expect(heading()).toBe("Dein Schlüssel");
    expect(text()).toContain("Schritt 2 von 3");
    expect(text()).toContain("Der alte Schlüssel gilt nicht mehr. Hier ist dein neuer.");
    await click("Schlüssel speichern");
    expect(heading()).toBe("Welche Ordner sollen auf dieses Gerät?");
    expect(text()).toContain("Schritt 3 von 3");
  });

  it("waits for both fields", async () => {
    const { mock } = await open();
    expect(document.activeElement).toBe(field("Adresse deines Servers"));
    expect(field("Adresse deines Servers").placeholder).toBe("drive.example.com");
    expect(button("Dateien zurückholen").getAttribute("aria-disabled")).toBe("true");
    await type(field("Adresse deines Servers"), SERVER);
    await click("Dateien zurückholen");
    expect(mock.calls).not.toContain("recoverWithKey");
    await type(field("Schlüssel"), KEY);
    expect(button("Dateien zurückholen").getAttribute("aria-disabled")).toBe("false");
  });

  // The link carries the pin of a server with a certificate of its own, so it goes first.
  it.each([
    ["the key field", "Schlüssel"],
    ["the address field", "Adresse deines Servers"],
  ])("fills both fields from a whole file pasted into %s and uses its link", async (_, label) => {
    const { mock } = await open();
    const recover = vi.spyOn(mock, "recoverAccount");
    expect(await paste(field(label), OLD_FILE)).toBe(true);
    expect(field("Adresse deines Servers").value).toBe(SERVER);
    expect(field("Schlüssel").value).toBe(`D7KQ${REST}`);
    expect(text()).toContain("Adresse und Schlüssel sind eingetragen.");
    await click("Dateien zurückholen");
    expect(recover).toHaveBeenCalledWith(
      MOCK_INPUTS.recoverLink,
      "D7KQM2XP9H4TRW8CZB3NF6JAQ1VEK5SY",
      "Arbeitslaptop",
    );
    expect(mock.calls).not.toContain("recoverWithKey");
    expect(heading()).toBe("Dein Schlüssel");
  });

  it("leaves a paste of one plain value to the field", async () => {
    await open();
    expect(await paste(field("Schlüssel"), KEY)).toBe(false);
    expect(await paste(field("Adresse deines Servers"), "https://drive.example.org")).toBe(false);
    expect(await paste(field("Schlüssel"), "Einkaufsliste")).toBe(false);
    // In the wrong field it goes where it belongs.
    expect(await paste(field("Adresse deines Servers"), KEY)).toBe(true);
    expect(field("Schlüssel").value).toBe(`D7KQ${REST}`);
    expect(field("Adresse deines Servers").value).toBe("");
    expect(text()).toContain("Jetzt fehlt nur noch die Adresse.");
  });

  it("fills the fields from the saved file", async () => {
    const { mock } = await open();
    await chooseFile(OLD_FILE);
    expect(field("Adresse deines Servers").value).toBe(SERVER);
    expect(field("Schlüssel").value).toBe(`D7KQ${REST}`);
    expect(all('[role="status"]').map((node) => node.textContent)).toContain(
      "Adresse und Schlüssel sind eingetragen.",
    );
    await click("Dateien zurückholen");
    expect(mock.calls).toContain("recoverAccount");
  });

  it("reads back the file this version saves", async () => {
    const first = await enter();
    await click("Dateien zurückholen");
    await click("Schlüssel speichern");
    const sheet = first.mock.sheet;
    if (!sheet) throw new Error("nothing saved");
    expect(sheet.fields[0]).toEqual({
      label: "Adresse deines Servers",
      value: "https://drive.example.org/",
    });
    expect(sheet.fields[1]?.label).toBe("Schlüssel");
    const saved = sheet.fields.map(({ label, value }) => `${label}: ${value}`).join("\n");
    const { mock } = await open();
    await chooseFile(`${sheet.title}\n\n${saved}\n\n${sheet.notes.join("\n")}\n`);
    expect(field("Schlüssel").value).toBe(sheet.fields[1]?.value);
    await click("Dateien zurückholen");
    expect(mock.calls).toContain("recoverAccount");
  });

  it("fills the fields from a file dropped anywhere in the window", async () => {
    await open();
    const file = new File([OLD_FILE], "key.txt");
    expect(await drag("dragover", [file])).toBe(true);
    expect(await drag("drop", [file])).toBe(true);
    expect(field("Schlüssel").value).toBe(`D7KQ${REST}`);
    // Dragged text stays with the field.
    expect(await drag("dragover", [])).toBe(false);
    await click("Zurück");
    expect(await drag("drop", [file])).toBe(false);
  });

  it("says when there is no key in a file, and does not read a huge one", async () => {
    await open();
    await chooseFile("Einkaufsliste: Milch, Brot");
    expect(document.querySelector('[role="alert"]')?.textContent).toBe(
      "In dieser Datei steht kein Schlüssel. Öffne die Datei, die du mit deinem Schlüssel gespeichert hast.",
    );
    const huge = new File([OLD_FILE, " ".repeat(70_000)], "big.txt");
    const read = vi.spyOn(huge, "text");
    await chooseFile(huge);
    expect(read).not.toHaveBeenCalled();
    expect(field("Schlüssel").value).toBe("");
    // The next file that fits clears the message.
    await chooseFile(OLD_FILE);
    expect(document.querySelector('[role="alert"]')).toBeNull();
  });

  it("uses the key alone once another address is typed, and the link again for its own", async () => {
    const { mock } = await open();
    await chooseFile(OLD_FILE);
    await type(field("Adresse deines Servers"), "offline.example.org");
    await click("Dateien zurückholen");
    expect(mock.calls).toContain("recoverWithKey");
    expect(mock.calls).not.toContain("recoverAccount");
    expect(text()).toContain("Der Server antwortet nicht.");
    await type(field("Adresse deines Servers"), SERVER);
    await click("Dateien zurückholen");
    expect(mock.calls).toContain("recoverAccount");
  });

  it("takes a link from the system and asks only for the key", async () => {
    const { mock } = await renderApp("deepLinkRecover");
    await wait(400);
    expect(field("Adresse deines Servers").value).toBe(SERVER);
    expect(text()).toContain("Die Adresse ist eingetragen. Jetzt fehlt nur noch dein Schlüssel.");
    expect(document.activeElement).toBe(field("Schlüssel"));
    await type(field("Schlüssel"), KEY);
    await click("Dateien zurückholen");
    expect(mock.calls).toContain("recoverAccount");
  });

  it("takes the link from the code on the paper where there is a camera", async () => {
    const mock = new MockBackend({ scenario: "setup" });
    await mock.setLanguage("de");
    mock.setCamera(true);
    vi.spyOn(mock, "scanWithCamera").mockResolvedValue(MOCK_INPUTS.recoverLink);
    await renderWith(mock);
    await click("Ich habe nur noch meinen Schlüssel");
    await click("Mit Kamera scannen");
    expect(field("Adresse deines Servers").value).toBe(SERVER);
    expect(document.activeElement).toBe(field("Schlüssel"));
  });

  it("reads a link typed in groups once typing pauses", async () => {
    await open();
    await type(field("Adresse deines Servers"), "hangar-drive://recover# AQ3f 9a12 c0sh eet");
    await wait(400);
    expect(field("Adresse deines Servers").value).toBe(SERVER);
  });

  it.each([
    ["hangar-drive://recover#damaged", "Der Link ist unvollständig."],
    ["hangar-drive://recover#insecure", "Dieser Server ist nicht verschlüsselt erreichbar"],
  ])("explains a link it cannot read: %s", async (link, message) => {
    await enter(KEY, link);
    await wait(400);
    expect(text()).toContain(message);
    expect(button("Dateien zurückholen").getAttribute("aria-disabled")).toBe("true");
  });

  it("goes on with address and key when only the file's link cannot be read", async () => {
    const { mock } = await open();
    await chooseFile(OLD_FILE.replace("AQ3f 9a12 c0sh eet", "dama ged"));
    expect(field("Adresse deines Servers").value).toBe(SERVER);
    await click("Dateien zurückholen");
    expect(mock.calls).toContain("recoverWithKey");
  });

  it("names a pairing link and switches to pairing", async () => {
    await enter(KEY, MOCK_INPUTS.pair);
    expect(text()).toContain("Das ist ein Kopplungslink");
    await click("Stattdessen koppeln");
    expect(heading()).toBe("Mit diesem Server verbinden?");
  });

  it.each([
    ["D7KQ", SERVER, "Im Schlüssel ist ein Tippfehler.", "Schlüssel"],
    [`H7KQ${REST}`, SERVER, "Das ist ein Schlüssel für Hangar.", "Schlüssel"],
    [
      `0000${REST}`,
      SERVER,
      "Zu diesem Schlüssel gibt es auf diesem Server kein Konto.",
      "Schlüssel",
    ],
    [`1111${REST}`, SERVER, "Dieser Schlüssel wurde durch einen neueren ersetzt.", "Schlüssel"],
    [KEY, "server", "Das ist keine Serveradresse.", "Adresse deines Servers"],
    [KEY, "offline.example.org", "Der Server antwortet nicht.", "Adresse deines Servers"],
    [KEY, "http://drive.example.org", "nur über https", "Adresse deines Servers"],
    [
      KEY,
      "old.example.org",
      "Dieser Server muss zuerst aktualisiert werden. Frag den Betreiber, oder öffne deine gespeicherte Datei.",
      "Adresse deines Servers",
    ],
  ])("explains a refusal: %s at %s", async (key, server, message, label) => {
    const { mock } = await enter(key, server);
    await click("Dateien zurückholen");
    expect(document.querySelector('[role="alert"]')?.textContent).toContain(message);
    expect(field(label).getAttribute("aria-invalid")).toBe("true");
    expect(heading()).toBe("Dateien zurückholen");
    expect(mock.calls.some((call) => call.startsWith("finishRecoveryCleanup"))).toBe(false);
    await type(field(label), "x");
    expect(document.querySelector('[role="alert"]')).toBeNull();
  });

  it("asks for the saved file when the key alone is not enough, and takes it", async () => {
    const { mock } = await enter(KEY, "own.example.org");
    await click("Dateien zurückholen");
    expect(text()).toContain("Bei diesem Server reicht der Schlüssel allein nicht.");
    await chooseFile(OLD_FILE);
    expect(text()).not.toContain("Bei diesem Server reicht der Schlüssel allein nicht.");
    await click("Dateien zurückholen");
    expect(mock.calls).toContain("recoverAccount");
    expect(heading()).toBe("Dein Schlüssel");
  });

  // Security review "recovery link as phishing": a link the key was not made for is refused with
  // a reason and the next step, and the flow stays on the first screen.
  it("refuses a link that does not belong to the key", async () => {
    await open();
    await paste(field("Schlüssel"), `hangar-drive://recover#foreign\n${KEY}`);
    await click("Dateien zurückholen");
    expect(text()).toContain("Die Datei oder der Link passt nicht zu deinem Schlüssel.");
    expect(text()).toContain("Hat dir jemand die Datei oder den Link geschickt, nutze sie nicht.");
    expect(text()).toContain("Schritt 1 von 3");
  });

  // Without a file or link the person only typed an address and a key, so the text speaks of these.
  it("points at the address when the typed key belongs to another server", async () => {
    const { mock } = await enter(KEY, "moved.example.org");
    button("Dateien zurückholen").focus();
    await click("Dateien zurückholen");
    expect(mock.calls).toContain("recoverWithKey");
    expect(document.querySelector('[role="alert"]')?.textContent).toBe(
      "Dieser Schlüssel passt nicht zu dieser Adresse. Prüfe die Adresse. Ist dein Server umgezogen, frag den Betreiber.",
    );
    expect(field("Adresse deines Servers").getAttribute("aria-invalid")).toBe("true");
    expect(field("Schlüssel").getAttribute("aria-invalid")).toBeNull();
    expect(document.activeElement).toBe(field("Adresse deines Servers"));
  });

  it("describes a field only by a text that is on screen", async () => {
    await open();
    const dangling = () =>
      all("[aria-describedby]").filter(
        (node) => document.getElementById(node.getAttribute("aria-describedby") ?? "") === null,
      );
    expect(dangling()).toEqual([]);
    await type(field("Schlüssel"), KEY);
    expect(field("Schlüssel").getAttribute("aria-describedby")).not.toBeNull();
    expect(dangling()).toEqual([]);
    for (const label of ["Schlüssel", "Adresse deines Servers"]) {
      await type(field(label), MOCK_INPUTS.pair);
      const hint = field(label).getAttribute("aria-describedby") ?? "";
      expect(document.getElementById(hint)?.textContent).toContain("Das ist ein Kopplungslink");
      expect(dangling()).toEqual([]);
      await type(field(label), "");
    }
  });

  it("asks about the address only for an older key that cannot check the server", async () => {
    const { mock } = await enter(`5555${REST}`, " https://drive.example.org/ ");
    await click("Dateien zurückholen");
    expect(heading()).toBe("Stimmt die Adresse?");
    expect(text()).toContain("Ist drive.example.org die Adresse deines Servers?");
    expect(mock.calls).not.toContain("recoveryDevices");
    // A file dropped now must not change what the question is about.
    await drag("drop", [new File([OLD_FILE], "key.txt")]);
    expect(text()).toContain("Ist drive.example.org die Adresse deines Servers?");
    await click("Zurück");
    expect(heading()).toBe("Dateien zurückholen");
    expect(field("Schlüssel").value).toBe(`5555${REST}`);
    expect(mock.calls.some((call) => call.startsWith("finishRecoveryCleanup"))).toBe(false);
    await click("Dateien zurückholen");
    await click("Ja, weiter");
    expect(mock.calls).toContain("finishRecoveryCleanup:3");
    expect(heading()).toBe("Dein Schlüssel");
  });

  it("asks about the address that was sent, also when the field changed meanwhile", async () => {
    const { mock } = await enter(`5555${REST}`, "https://drive.example.org/");
    const send = mock.recoverWithKey.bind(mock);
    let release = () => {};
    const gate = new Promise<void>((resolve) => {
      release = resolve;
    });
    vi.spyOn(mock, "recoverWithKey").mockImplementation(async (...args) => {
      await gate;
      return send(...args);
    });
    await click("Dateien zurückholen");
    await type(field("Adresse deines Servers"), "https://other.example.org/");
    release();
    await flush();
    expect(text()).toContain("Ist drive.example.org die Adresse deines Servers?");
  });

  // Follow-up check N-2: removing old devices asks natively with their names; after a "no" the
  // person chooses from the list, and nothing went on.
  it("shows the old devices to choose from after a no in the system's question", async () => {
    const { mock } = await reachList();
    expect(checked()).toEqual([true, true, true]);
    expect((await mock.getSnapshot()).setup).toBe("needed");
    await click(all('.choice-list input[type="checkbox"]')[0] ?? document.body);
    await click("Dateien zurückholen");
    expect(mock.calls).toContain("finishRecoveryCleanup:2");
    expect(heading()).toBe("Dein Schlüssel");
  });

  // ADR 0001, "the engine on the recovery in one piece": before the join the names are sealed,
  // so a device is named by the day it was added, never by an empty line; every device starts
  // chosen, and the step says what the button does and that stopping before changes nothing.
  it("names the old devices by the day they were added, all of them chosen", async () => {
    await reachList();
    const names = all(".choice-list .row-name").map((name) => name.textContent);
    expect(names).toEqual([
      "Gerät, hinzugefügt am 27. Oktober 2026",
      "Gerät, hinzugefügt am 3. Oktober 2026",
      "Gerät, hinzugefügt am 22. Oktober 2025",
    ]);
    expect(checked()).toEqual([true, true, true]);
    expect(all('.choice-list input[type="checkbox"]')[0]?.getAttribute("aria-label")).toBe(
      "„Gerät, hinzugefügt am 27. Oktober 2026“ entfernen",
    );
    expect(text()).toContain(
      "Erst mit „Dateien zurückholen“ kommt dieses Gerät in dein Konto. Dein alter Schlüssel gilt danach nicht mehr. Brichst du vorher ab, bleibt alles, wie es war.",
    );
  });

  it("keeps every old device when none is chosen, and the key still renews", async () => {
    const { mock } = await reachList();
    for (const box of all('.choice-list input[type="checkbox"]')) await click(box);
    await click("Dateien zurückholen");
    expect(mock.calls).toContain("finishRecoveryCleanup:0");
    expect(heading()).toBe("Dein Schlüssel");
  });

  it("ends without a change when the list is cancelled", async () => {
    const { mock } = await reachList();
    await click("Abbrechen");
    expect(text()).toContain("Ich habe nur noch meinen Schlüssel");
    expect(mock.calls.some((call) => call.startsWith("finishRecoveryCleanup"))).toBe(false);
    expect((await mock.getSnapshot()).setup).toBe("needed");
  });

  // Security review "recovery" M1: a device added in between is shown, chosen, and nothing was
  // written; the choice made so far stays, and the next try finishes.
  it("shows the new list when the account's devices changed in between", async () => {
    const { mock } = await reachList(`4444${REST}`);
    await click(all('.choice-list input[type="checkbox"]')[2] ?? document.body);
    await click("Dateien zurückholen");
    expect(heading()).toBe("Alte Geräte entfernen");
    expect(text()).toContain(
      "Die Geräte deines Kontos haben sich gerade geändert. Prüfe die Liste noch einmal.",
    );
    expect((await mock.getSnapshot()).setup).toBe("needed");
    expect(checked()).toEqual([true, true, false, true]);
    expect(all(".choice-list .row-name").at(-1)?.textContent).toBe(
      "Gerät, hinzugefügt am 26. November 2026",
    );
    await click("Dateien zurückholen");
    expect(mock.calls).toContain("finishRecoveryCleanup:3");
    expect(heading()).toBe("Dein Schlüssel");
  });

  it("shows the list, not another automatic try, when the devices changed at once", async () => {
    const { mock } = await enter(`4444${REST}`);
    await click("Dateien zurückholen");
    expect(heading()).toBe("Alte Geräte entfernen");
    expect(checked()).toEqual([true, true, true, true]);
    expect(mock.calls.filter((call) => call.startsWith("finishRecoveryCleanup"))).toHaveLength(1);
    expect((await mock.getSnapshot()).setup).toBe("needed");
  });

  // The key can stop working between the steps (another device removed its recovery device): the
  // recovery is over, and it starts again with the same server.
  it("offers to start again when the key stopped working in between", async () => {
    const { mock } = await enter(`2222${REST}`);
    await click("Dateien zurückholen");
    expect(text()).toContain(
      "Die Wiederherstellung ist nicht abgeschlossen. Starte sie noch einmal. Dieser Schlüssel wurde durch einen neueren ersetzt. Nimm den neueren.",
    );
    expect(all(".choice-list")).toHaveLength(0);
    expect((await mock.getSnapshot()).setup).toBe("needed");
    await click("Von vorn beginnen");
    expect(heading()).toBe("Dateien zurückholen");
    expect(text()).toContain("Schritt 1 von 3");
    expect(field("Adresse deines Servers").value).toBe(SERVER);
    expect(field("Schlüssel").value).toBe("");
  });

  // A server that does not answer: the step stays, and trying again finishes.
  it("tries the last step again when the server did not answer", async () => {
    const { mock } = await enter(`3333${REST}`);
    await click("Dateien zurückholen");
    expect(heading()).toBe("Alte Geräte entfernen");
    expect(text()).toContain("Der Server antwortet nicht.");
    expect(checked()).toEqual([true, true, true]);
    // The same step finishes the recovery, and the button says so.
    expect(maybeButton("Dateien zurückholen")).toBeUndefined();
    await click("Erneut versuchen");
    expect(mock.calls.filter((call) => call === "finishRecoveryCleanup:3")).toHaveLength(2);
    expect(heading()).toBe("Dein Schlüssel");
  });

  it("offers another try when the old devices cannot be read", async () => {
    const { mock } = await enter();
    vi.spyOn(mock, "recoveryDevices").mockRejectedValueOnce(new BackendError("busy", "busy"));
    await click("Dateien zurückholen");
    expect(document.querySelector('[role="alert"]')).not.toBeNull();
    expect(mock.calls.some((call) => call.startsWith("finishRecoveryCleanup"))).toBe(false);
    await click("Erneut versuchen");
    expect(heading()).toBe("Dein Schlüssel");
  });
});

// Security review "recovery" H1: a recovery that sent its change but could not join yet is
// finished by the engine; the window says so calmly, offers no other door, and typing the code
// again finishes it as well.
describe("a pending recovery", () => {
  const CODE = "d7kq-m2xp-9h4t-rw8c-zb3n-f6ja-q1ve-k5sy";

  it("takes the place of the welcome, without the other doors", async () => {
    await renderApp("recoveryPending");
    expect(heading()).toBe("Wiederherstellung wird abgeschlossen …");
    expect(text()).toContain(
      "Hangar Drive fügt dieses Gerät deinem Konto hinzu, sobald dein Server erreichbar ist. Das geschieht von selbst, du musst nichts tun.",
    );
    expect(document.querySelector('[role="status"]')?.textContent).toContain("Hangar Drive fügt");
    expect(maybeButton("Mit Einladungslink starten")).toBeUndefined();
    expect(maybeButton("Ich nutze Hangar Drive schon auf einem anderen Gerät")).toBeUndefined();
    expect(maybeButton("Zurücksetzen")).toBeUndefined();
    expect(button("Schlüssel erneut eingeben")).toBeTruthy();
  });

  it("opens only the sheet's link while it is pending", async () => {
    const { mock } = await renderApp("recoveryPending");
    act(() => {
      mock.openLink(MOCK_INPUTS.inviteDeep);
    });
    await wait(400);
    expect(heading()).toBe("Wiederherstellung wird abgeschlossen …");
    act(() => {
      mock.openLink(MOCK_INPUTS.recoverLink);
    });
    await wait(400);
    expect(heading()).toBe("Dateien zurückholen");
  });

  it("is finished by typing the key again, and the setup stays for the next steps", async () => {
    const { mock } = await renderApp("recoveryPending");
    await click("Schlüssel erneut eingeben");
    expect(heading()).toBe("Dateien zurückholen");
    await type(field("Adresse deines Servers"), "drive.example.org");
    await type(field("Schlüssel"), CODE);
    // The pending device joins in this call: the account exists, the setup stays on screen.
    let shown = "";
    const finish = mock.finishRecoveryCleanup.bind(mock);
    vi.spyOn(mock, "finishRecoveryCleanup").mockImplementationOnce(async (remove) => {
      expect((await mock.getSnapshot()).setup).toBe("done");
      shown = heading();
      return finish(remove);
    });
    await click("Dateien zurückholen");
    expect(shown).toBe("Dateien zurückholen");
    expect(heading()).toBe("Dein Schlüssel");
  });

  // Follow-up review LOW 7: a way out stays, behind a warning and the native question, so a
  // recovery whose server is gone does not lock the device in this screen.
  it("discards the recovery only after the warning and the native question", async () => {
    const { mock } = await renderApp("recoveryPending");
    await click("Wiederherstellung verwerfen …");
    expect(document.querySelector('[role="alert"]')?.textContent).toContain(
      "Die Wiederherstellung ist noch nicht abgeschlossen",
    );
    expect(button("Trotzdem zurücksetzen").className).toContain("danger");
    await click("Abbrechen");
    expect(maybeButton("Trotzdem zurücksetzen")).toBeUndefined();
    await click("Wiederherstellung verwerfen …");
    mock.controls.nativeConfirm = "no";
    await click("Trotzdem zurücksetzen");
    expect(mock.calls).toContain("resetDeviceDiscardingRecovery");
    expect(heading()).toBe("Wiederherstellung wird abgeschlossen …");
    mock.controls.nativeConfirm = "yes";
    await click("Trotzdem zurücksetzen");
    expect(heading()).toBe("Willkommen bei Hangar Drive");
  });

  it("comes back to the notice when the first step is left", async () => {
    await renderApp("recoveryPending");
    await click("Schlüssel erneut eingeben");
    await click("Zurück");
    expect(heading()).toBe("Wiederherstellung wird abgeschlossen …");
  });
});

describe("the saved and printed key", () => {
  it("prints and saves the sheet with server, IDs, anchor and link, worded in German", async () => {
    const { mock } = await renderApp("setup");
    await click("Mit Einladungslink starten");
    await click("Einfügen");
    await wait(400);
    await click("Weiter");
    await click("Andere Wege");
    expect(text()).toContain("https://drive.example.org/");
    expect(text()).toContain(MOCK_INPUTS.recoverLink);
    await click("Drucken");
    const sheet = mock.sheet;
    expect(sheet?.title).toBe("Hangar Drive: dein Schlüssel");
    expect(sheet?.language).toBe("de-DE");
    expect(sheet?.qrLink).toBe(MOCK_INPUTS.recoverLink);
    const labels = sheet?.fields.map((entry) => entry.label) ?? [];
    expect(labels).toEqual([
      "Adresse deines Servers",
      "Schlüssel",
      "Server-Kennung",
      "Konto-Kennung",
      "Prüfwert des Kontos",
      "Link zum Einfügen",
      "Erstellt am",
      "Gerät",
    ]);
    expect(sheet?.fields.at(-1)?.value).toBe("Arbeitslaptop");
    expect(sheet?.notes.join(" ")).not.toMatch(/D7KQ|[0-9A-Z]{4} [0-9A-Z]{4}/);
    expect(sheet?.notes.at(-1)).toBe(
      "So geht es: Installiere Hangar Drive, wähle „Ich habe nur noch meinen Schlüssel“ und gib Adresse und Schlüssel ein. Hast du die Datei noch, öffne sie dort einfach.",
    );
    await click("Schlüssel speichern");
    expect(mock.calls).toContain("saveRecoveryFile");
    expect(mock.sheet?.fileName).toMatch(
      /^Hangar Drive Schlüssel \d{4}-\d\d-\d\d \d\d-\d\d-\d\d\.txt$/,
    );
  });
});

describe("the invite, made simple", () => {
  const TOKEN = "k7Qm2xR9k7Qm2xR9k7Qm2x";
  const INVITE = `https://drive.example.org/join#${TOKEN}`;
  const MAIL = `Hallo Alex,\nhier ist dein Link: ${INVITE}.\nViele Grüße`;

  async function connect() {
    const harness = await renderApp("setup");
    await click("Mit Einladungslink starten");
    return harness;
  }

  async function toKey() {
    const harness = await connect();
    await click("Einfügen");
    await wait(400);
    await click("Weiter");
    expect(heading()).toBe("Dein Schlüssel");
    return harness;
  }

  it("takes the invite out of a mail's text pasted into the field", async () => {
    await connect();
    const input = field("Einladungslink");
    const event = new Event("paste", { bubbles: true, cancelable: true });
    Object.defineProperty(event, "clipboardData", { value: { getData: () => MAIL } });
    act(() => {
      input.dispatchEvent(event);
    });
    await flush();
    expect(event.defaultPrevented).toBe(true);
    expect(field("Einladungslink").value).toBe(INVITE);
    await wait(400);
    expect(text()).toContain("Verbunden mit drive.example.org");
  });

  it("takes the invite out of a line of text typed into the field", async () => {
    await connect();
    await type(field("Einladungslink"), `Hier ist dein Link: ${INVITE}. Viele Grüße`);
    expect(field("Einladungslink").value).toBe(INVITE);
  });

  it("takes the invite out of a mail's text with the paste button", async () => {
    const { mock } = await connect();
    mock.controls.clipboard = MAIL;
    await click("Einfügen");
    expect(field("Einladungslink").value).toBe(INVITE);
    await wait(400);
    expect(text()).toContain("Verbunden mit drive.example.org");
  });

  it("still reads a link that was broken over lines", async () => {
    await connect();
    await type(field("Einladungslink"), "https://drive.example.org/join#k7Qm\n2xR9");
    expect(field("Einladungslink").value).toBe("https://drive.example.org/join#k7Qm2xR9");
    await wait(400);
    expect(text()).toContain("Verbunden mit drive.example.org");
  });

  it("asks no device name, and sends the computer's", async () => {
    const { mock } = await connect();
    const begin = vi.spyOn(mock, "beginAccount");
    await click("Einfügen");
    await wait(400);
    expect(text()).not.toContain("Name dieses Geräts");
    await click("Weiter");
    expect(begin).toHaveBeenCalledWith(MOCK_INPUTS.invite, "Arbeitslaptop");
  });

  it("checks again after the server did not answer", async () => {
    const { mock } = await connect();
    vi.spyOn(mock, "checkInvite").mockResolvedValueOnce({ ok: false, error: "unreachable" });
    await click("Einfügen");
    await wait(400);
    expect(text()).toContain("Der Server aus dem Link antwortet nicht.");
    await click("Erneut versuchen");
    await wait(400);
    expect(text()).toContain("Verbunden mit drive.example.org");
    await click("Weiter");
    expect(heading()).toBe("Dein Schlüssel");
  });

  it("checks again when the paste button brings the same link once more", async () => {
    const { mock } = await connect();
    vi.spyOn(mock, "checkInvite").mockResolvedValueOnce({ ok: false, error: "unreachable" });
    await click("Einfügen");
    await wait(400);
    await click("Einfügen");
    await wait(400);
    expect(text()).toContain("Verbunden mit drive.example.org");
  });

  it("says so when the check itself failed, and tries again", async () => {
    const { mock } = await connect();
    vi.spyOn(mock, "checkInvite").mockRejectedValueOnce(
      new BackendError("unexpected", "check_invite"),
    );
    await click("Einfügen");
    await wait(400);
    expect(text()).toContain("Etwas ist schiefgegangen.");
    await click("Erneut versuchen");
    await wait(400);
    expect(text()).toContain("Verbunden mit drive.example.org");
  });

  it("says that it is working while the invite is checked once more", async () => {
    const { mock } = await connect();
    await click("Einfügen");
    await wait(400);
    let release: () => void = () => undefined;
    const original = mock.beginAccount.bind(mock);
    vi.spyOn(mock, "beginAccount").mockImplementationOnce(
      (link, name) =>
        new Promise((resolve) => {
          release = () => {
            resolve(original(link, name));
          };
        }),
    );
    await click("Weiter");
    expect(all('[role="status"]').map((node) => node.textContent)).toContain(
      "Einladung wird geprüft …",
    );
    release();
    await flush();
    expect(heading()).toBe("Dein Schlüssel");
  });

  it("shows the key with one big button, the other ways folded away", async () => {
    await toKey();
    expect(all(".step-form .button.primary").map((element) => element.textContent)).toEqual([
      "Schlüssel speichern",
    ]);
    const other = button("Andere Wege").closest("details");
    expect(other?.open).toBe(false);
    expect(button("Drucken").closest("details")).toBe(other);
    expect(button("Kopieren").closest("details")).toBe(other);
    expect(text()).toContain("https://drive.example.org/");
  });

  it("does not leave the key on screen for a link that arrives meanwhile", async () => {
    const { mock } = await toKey();
    act(() => {
      mock.openLink(MOCK_INPUTS.pair);
    });
    await wait(400);
    expect(heading()).toBe("Dein Schlüssel");
    // Back in step 1 nothing holds the setup any more: the next link opens its door.
    await click("Zurück");
    act(() => {
      mock.openLink(MOCK_INPUTS.pair);
    });
    await wait(400);
    expect(heading()).toBe("Mit diesem Server verbinden?");
  });

  it("offers no way back once the key is saved, and names a server that did not answer", async () => {
    const { mock } = await toKey();
    vi.spyOn(mock, "confirmRecoveryGroup").mockRejectedValueOnce(
      new BackendError("offline", "confirm_recovery_group"),
    );
    await click("Schlüssel speichern");
    expect(heading()).toBe("Dein Schlüssel");
    expect(maybeButton("Zurück")).toBeUndefined();
    expect(text()).toContain("Der Server antwortet nicht.");
    await click("Weiter");
    expect(heading()).toBe("Wo sollen deine Dateien liegen?");
  });

  it("never points at the settings, which the setup does not have", async () => {
    const { mock } = await toKey();
    vi.spyOn(mock, "confirmRecoveryGroup").mockRejectedValueOnce(
      new BackendError("unexpected", "confirm_recovery_group"),
    );
    await click("Schlüssel speichern");
    expect(text()).toContain("Etwas ist schiefgegangen.");
    expect(text()).not.toContain("Einstellungen");
  });

  it("lets the person try again when the folder's place cannot be read", async () => {
    const { mock } = await toKey();
    vi.spyOn(mock, "defaultFolderPlace").mockRejectedValueOnce(
      new BackendError("unexpected", "default_folder_place"),
    );
    await click("Schlüssel speichern");
    expect(heading()).toBe("Wo sollen deine Dateien liegen?");
    expect(text()).toContain("Etwas ist schiefgegangen.");
    await click("Erneut versuchen");
    expect(text()).toContain("C:\\Users\\Alex\\Hangar Drive");
    await click("Fertig");
    expect(heading()).toBe("Alles bereit");
  });

  it("starts with the welcome after a reset, not with a link of the last setup", async () => {
    const { mock } = await renderApp("setup");
    act(() => {
      mock.openLink(MOCK_INPUTS.inviteDeep);
    });
    await wait(400);
    await click("Weiter");
    await click("Schlüssel speichern");
    await click("Fertig");
    await click("Zum Fenster");
    expect(heading()).toBe("Alles aktuell");
    await act(async () => {
      await mock.resetDevice();
    });
    await flush();
    expect(heading()).toBe("Willkommen bei Hangar Drive");
  });
});

describe("folders and devices that cannot be read while pairing", () => {
  async function toDevices() {
    const harness = await renderApp("setup", { timeScale: 0.04 });
    harness.mock.controls.clipboard = MOCK_INPUTS.pair;
    await click("Ich nutze Hangar Drive schon auf einem anderen Gerät");
    await click("Einfügen");
    await wait(ARM_DELAY_MS + 50);
    await click("Verbinden");
    await wait(1100);
    expect(heading()).toBe("Das sind deine Geräte?");
    return harness;
  }

  it("tries the devices again", async () => {
    const harness = await renderApp("setup", { timeScale: 0.04 });
    vi.spyOn(harness.mock, "listDevices").mockRejectedValueOnce(
      new BackendError("unexpected", "list_devices"),
    );
    harness.mock.controls.clipboard = MOCK_INPUTS.pair;
    await click("Ich nutze Hangar Drive schon auf einem anderen Gerät");
    await click("Einfügen");
    await wait(ARM_DELAY_MS + 50);
    await click("Verbinden");
    await wait(1100);
    expect(text()).toContain("Etwas ist schiefgegangen.");
    await click("Erneut versuchen");
    expect(text()).toContain("Büro-PC");
    await click("Ja, das sind meine");
    expect(heading()).toBe("Welche Ordner sollen auf dieses Gerät?");
  });

  it("tries the folders again instead of loading for ever", async () => {
    const { mock } = await toDevices();
    vi.spyOn(mock, "listAccountFolders").mockRejectedValueOnce(
      new BackendError("unexpected", "list_account_folders"),
    );
    await click("Ja, das sind meine");
    expect(text()).toContain("Etwas ist schiefgegangen.");
    await click("Erneut versuchen");
    expect(text()).toContain("Auf diesem Computer sind 120 GB frei.");
  });

  it("finishes an account without folders", async () => {
    const { mock } = await toDevices();
    vi.spyOn(mock, "listAccountFolders").mockResolvedValue({ folders: [], free: 1_000 });
    await click("Ja, das sind meine");
    expect(text()).toContain("In deinem Konto gibt es noch keine Ordner.");
    expect(text()).not.toContain("Wähle mindestens einen Ordner.");
    await click("Fertig");
    expect(heading()).toBe("Alles aktuell");
  });

  it("says why cancelling the wait did not work", async () => {
    const harness = await renderApp("setup", { timeScale: 1 });
    harness.mock.controls.clipboard = MOCK_INPUTS.pair;
    await click("Ich nutze Hangar Drive schon auf einem anderen Gerät");
    await click("Einfügen");
    await wait(ARM_DELAY_MS + 50);
    await click("Verbinden");
    expect(text()).toContain("Bestätige jetzt auf deinem anderen Gerät.");
    vi.spyOn(harness.mock, "cancelPairing").mockRejectedValueOnce(
      new BackendError("unexpected", "cancel_pairing"),
    );
    await click("Abbrechen");
    expect(text()).toContain("Etwas ist schiefgegangen.");
  });
});
