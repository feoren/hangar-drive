; Hooks of the Tauri NSIS installer (tauri.conf.json, bundle.windows.nsis.installerHooks).
;
; Uninstall (security review L1, narrowed after the installer upgrade finding): before the files
; go, the app forgets the account on this device only when the person ticked the uninstaller's
; "delete app data" box (worded in windows/German.nsh and windows/English.nsh to name the device
; keys). `--uninstall-cleanup` then deletes the device identity and the epoch secrets from the
; Windows Credential Manager and removes the index and settings files (with a per-user install
; they share $INSTDIR, which the uninstaller removes once it is empty). The synced files stay.
;
; Without the tick everything stays, because an interactive upgrade or downgrade runs this same
; uninstaller: the newer installer's preselected "uninstall before installing" starts it without
; /UPDATE ($UpdateMode is 1 only when the updater ran the installer with /UPDATE), so a check of
; $UpdateMode alone would wipe the device's keys on every manual upgrade. The box's state is read
; when the confirmation page is left (un.ConfirmLeave of the Tauri template), before the
; uninstall section runs; a silent (/S) or passive (/P) uninstall never shows that page, so the
; state stays empty and the keys stay. A running Hangar Drive is closed first, so it does not
; hold the index open or write its secrets back.
;
; Autostart: the Tauri template already deletes the Run value "${PRODUCTNAME}" in
; HKCU\...\CurrentVersion\Run outside update mode (tauri-cli 2.12.6, read in its embedded
; installer.nsi). The autostart plugin (auto-launch) also writes a value of that name under
; Explorer\StartupApproved\Run, the Task Manager's on/off switch; it is removed here the same way,
; so an uninstall leaves no autostart trace. An update keeps both.
;
; Hangar family: the app writes install.json into $LOCALAPPDATA\${BUNDLEID} (the identifier, a
; folder of its own beside the index and settings folder) on every start, so Hangar and Hangar
; Note find it (src/family.rs). Every uninstall outside update mode removes it, ticked box or not,
; so the sisters stop offering "Open"; the folder goes too once it is empty. An update keeps it,
; and the updated app writes it again at its next start.
;
; Explorer context menu: the app writes its verbs below HKCU\Software\Classes (src/explorer,
; menu.rs OWNED_VERBS, the same three keys). Every uninstall outside update mode removes them, so
; no menu entry is left that starts a program that is gone; an update keeps them, and a manual
; upgrade's uninstall removes them until the new app writes them again at its first snapshot.
!macro NSIS_HOOK_PREUNINSTALL
  ${If} $UpdateMode <> 1
    DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run" "${PRODUCTNAME}"
    Delete "$LOCALAPPDATA\${BUNDLEID}\install.json"
    RMDir "$LOCALAPPDATA\${BUNDLEID}"
    DeleteRegKey HKCU "Software\Classes\*\shell\HangarDrive.Show"
    DeleteRegKey HKCU "Software\Classes\*\shell\HangarDrive.Versions"
    DeleteRegKey HKCU "Software\Classes\Directory\shell\HangarDrive.Show"
  ${EndIf}
  ${If} $UpdateMode <> 1
  ${AndIf} $DeleteAppDataCheckboxState = 1
    !insertmacro CheckIfAppIsRunning "$INSTDIR\${MAINBINARYNAME}.exe" "${PRODUCTNAME}"
    ExecWait '"$INSTDIR\${MAINBINARYNAME}.exe" --uninstall-cleanup'
  ${EndIf}
!macroend
