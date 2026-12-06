// "Notizen von Hangar Note synchronisieren" in the settings (ADR 0003, section 4): shown once
// Hangar's notes folder exists on this device and Hangar is ready for it (a Hangar too old hides
// it). On asks for the card in the main window, which asks the person; off ends the sync after a
// native question in the shell (or says "no" to a request still waiting). A refused folder names
// the folder on the way.

import { useT } from "../i18n";
import { SwitchRow } from "../settings/SettingRows";
import { Feedback } from "../ui/parts";
import { errorText } from "../ui/useAsync";
import { RefusalText, problemText } from "./NotesCard";
import { useNotes } from "./NotesContext";
import { notesSwitch, switchRefusal } from "./notesModel";

export function NotesSetting() {
  const t = useT();
  const notes = useNotes();
  if (notes?.view == null) return null;
  const toggle = notesSwitch(notes.view);
  if (toggle === null) return null;
  const refusal = switchRefusal(notes.view);
  const hasFeedback =
    toggle.note !== null || refusal !== null || notes.problem !== null || notes.error !== null;
  const feedback = hasFeedback ? (
    <>
      {toggle.note === "answerCard" && (
        <Feedback tone="info">{t("settings.notesAnswerCard")}</Feedback>
      )}
      {refusal !== null && (
        <div className="notes-refusal">
          <RefusalText refusal={refusal} />
        </div>
      )}
      {notes.problem !== null && <Feedback tone="error">{problemText(notes.problem, t)}</Feedback>}
      {notes.error !== null && <Feedback tone="error">{errorText(notes.error, t)}</Feedback>}
    </>
  ) : undefined;
  return (
    <SwitchRow
      label={t("settings.notes")}
      help={t("settings.notesHelp")}
      checked={toggle.on}
      disabled={notes.pending}
      onChange={(on) => {
        void notes.run((backend) =>
          on
            ? backend.notesEnable()
            : toggle.off === "end"
              ? backend.notesEnd()
              : backend.notesDecline(),
        );
      }}
    >
      {feedback}
    </SwitchRow>
  );
}
