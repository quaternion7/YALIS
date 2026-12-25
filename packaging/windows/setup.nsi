Unicode true
RequestExecutionLevel admin
ManifestDPIAware true
Name "YALIS"
OutFile "${OUTFILE}"
InstallDir "$PROGRAMFILES64\YALIS"
ShowInstDetails show
ShowUninstDetails show
!include "x64.nsh"
!include "LogicLib.nsh"
!include "FileFunc.nsh"
!include "MUI2.nsh"
!insertmacro MUI_PAGE_INSTFILES
!define MUI_FINISHPAGE_RUN
!define MUI_FINISHPAGE_RUN_FUNCTION StartTray
!define MUI_FINISHPAGE_RUN_TEXT "Open YALIS"
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"

Function StartTray
    ; Explorer launches the tray under the interactive user's token.
    Exec '"$WINDIR\explorer.exe" "$SMPROGRAMS\YALIS.lnk"'
FunctionEnd

Section
    ${IfNot} ${RunningX64}
        SetErrorLevel 1
        Abort "YALIS requires 64-bit Windows."
    ${EndIf}
    SetShellVarContext all
    InitPluginsDir
    SetOutPath "$PLUGINSDIR"
    File "${PAYLOAD}\yalis.exe"
    File "${PAYLOAD}\yalis-audio-worker.exe"
    File "${PAYLOAD}\yalis-windows-session.exe"
    File "${PAYLOAD}\install.json"
    File "${PAYLOAD}\maintenance.ps1"
    File "${PAYLOAD}\yalis.ico"
    !if /FileExists "${PAYLOAD}\THIRD-PARTY.txt"
        File "${PAYLOAD}\THIRD-PARTY.txt"
    !endif
    WriteUninstaller "$PLUGINSDIR\Uninstall.exe"
    StrCpy $2 Install
    ${GetParameters} $3
    ClearErrors
    ${GetOptions} $3 "/ROLLBACK" $4
    ${IfNot} ${Errors}
        StrCpy $2 Rollback
    ${EndIf}
    ${DisableX64FSRedirection}
    nsExec::ExecToStack '"$SYSDIR\WindowsPowerShell\v1.0\powershell.exe" -NoLogo -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "$PLUGINSDIR\maintenance.ps1" $2'
    Pop $0
    Pop $1
    DetailPrint "$1"
    ${EnableX64FSRedirection}
    ${If} $0 != 0
        SetErrorLevel 1
        Abort "YALIS setup failed. Select Show details for the error."
    ${EndIf}
SectionEnd

Section "Uninstall"
    ; Run the installed maintenance code only from the protected fixed location.
    ${DisableX64FSRedirection}
    nsExec::ExecToStack '"$SYSDIR\WindowsPowerShell\v1.0\powershell.exe" -NoLogo -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "$PROGRAMFILES64\YALIS\maintenance.ps1" Uninstall'
    Pop $0
    Pop $1
    DetailPrint "$1"
    ${EnableX64FSRedirection}
    ${If} $0 != 0
        SetErrorLevel 1
        Abort "YALIS uninstall failed. Select Show details for the error."
    ${EndIf}
SectionEnd
