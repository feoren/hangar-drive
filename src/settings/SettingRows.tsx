// The building blocks of the settings window: a group with its heading, and a row with a switch.
// Shared by the settings (SettingsDialog.tsx) and the Updates group (update/UpdateViews.tsx).

import { useId, type ReactNode } from "react";

/** A group of settings: a short heading over one or more cards. */
export function SettingsGroup({
  title,
  children,
}: {
  readonly title: string;
  readonly children: ReactNode;
}) {
  const headingId = useId();
  return (
    <section className="settings-group" aria-labelledby={headingId}>
      <h3 id={headingId} className="settings-heading">
        {title}
      </h3>
      {children}
    </section>
  );
}

/**
 * One on or off setting as a row: its name and a line of help on the left, the switch on the
 * right. The whole row toggles; the switch is named by the title alone and described by the help.
 */
export function SwitchRow({
  label,
  help,
  checked,
  disabled = false,
  onChange,
  children,
}: {
  readonly label: string;
  readonly help?: string;
  readonly checked: boolean;
  readonly disabled?: boolean;
  readonly onChange: (on: boolean) => void;
  /** Feedback below the row, such as an error from saving. */
  readonly children?: ReactNode;
}) {
  const id = useId();
  const labelId = useId();
  const helpId = useId();
  return (
    <div className="setting-row">
      <label className="setting-text" htmlFor={id}>
        <span id={labelId} className="setting-title">
          {label}
        </span>
        {help !== undefined && (
          <span id={helpId} className="setting-help">
            {help}
          </span>
        )}
      </label>
      <label className="switch" htmlFor={id}>
        <input
          id={id}
          type="checkbox"
          role="switch"
          checked={checked}
          aria-labelledby={labelId}
          aria-describedby={help !== undefined ? helpId : undefined}
          disabled={disabled}
          onChange={(event) => {
            onChange(event.target.checked);
          }}
        />
        <span className="switch-track" aria-hidden="true" />
      </label>
      {children !== undefined && children !== null && children !== false && (
        <div className="setting-feedback">{children}</div>
      )}
    </div>
  );
}
