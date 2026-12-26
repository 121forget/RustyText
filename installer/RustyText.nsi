; RustyText NSIS installer
;
; Build from the project root with scripts/build-installer.ps1, which passes:
;   /DAPP_VERSION=x.y.z /DSOURCE_EXE=<abs exe> /DOUT_FILE=<abs installer>
;
; RustyText application identifiers:
;   product  : RustyText
;   exe      : rustytext.exe
;   app id   : top.xylitol.rustytext
;   protocol : rustytext
;   run key  : RustyText
;   uninstall: HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\RustyText
;
; Only current-user keys are written. No WebView2, shared SDK, original
; TextGO paths or registry keys are touched.

Unicode true

!ifndef APP_VERSION
  !define APP_VERSION "0.5.2"
!endif
!ifndef SOURCE_EXE
  !define SOURCE_EXE "..\target\release\rustytext.exe"
!endif
!ifndef OUT_FILE
  !define OUT_FILE "..\target\installer\RustyText-${APP_VERSION}-setup.exe"
!endif
!ifndef PUBLISHER
  !define PUBLISHER "RustyText"
!endif

!define APP_NAME "RustyText"
!define APP_EXE "rustytext.exe"
!define APP_ICON "RustyText.ico"
!define APP_ICON_SOURCE "..\app\rustytext-native\assets\app.ico"
!define PRESET_FILE "preset.json"
!define PRESET_SOURCE "..\app\rustytext-native\assets\preset.json"
!define PRESET_REQUEST_FILE "preset-request.json"
!define PRESET_APPLIED_FILE "preset-applied.json"
; Must match TRAY_CLASS in app/rustytext-native/src/main.rs, including in older builds.
!define TRAY_CLASS "RustyTextTrayWindow"
!define APP_ID "top.xylitol.rustytext"
!define PROTOCOL "rustytext"
!ifndef UNINSTALL_KEY
  !define UNINSTALL_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\RustyText"
!endif
!ifndef RUN_KEY
  !define RUN_KEY "Software\Microsoft\Windows\CurrentVersion\Run"
!endif
!ifndef START_FOLDER
  !define START_FOLDER "RustyText"
!endif
!ifndef PROGRAMS_DIR
  !define PROGRAMS_DIR "$SMPROGRAMS"
!endif
; Can be overridden at compile time for isolated verification builds.
!ifndef APPDATA_DIR
  !define APPDATA_DIR "$APPDATA"
!endif
!ifndef DESKTOP_DIR
  !define DESKTOP_DIR "$DESKTOP"
!endif
!ifndef DESKTOP_LINK
  !define DESKTOP_LINK "${APP_NAME}.lnk"
!endif
!ifndef CLASS_KEY
  !define CLASS_KEY "Software\Classes\${PROTOCOL}"
!endif

Name "${APP_NAME}"
OutFile "${OUT_FILE}"
InstallDir "$LOCALAPPDATA\Programs\${APP_NAME}"
InstallDirRegKey HKCU "${UNINSTALL_KEY}" "InstallLocation"
RequestExecutionLevel user
SetCompressor /SOLID lzma
ShowInstDetails show
ShowUninstDetails show

VIProductVersion "${APP_VERSION}.0"
VIAddVersionKey /LANG=2052 "ProductName" "${APP_NAME}"
VIAddVersionKey /LANG=2052 "FileDescription" "${APP_NAME} installer"
VIAddVersionKey /LANG=2052 "FileVersion" "${APP_VERSION}"
VIAddVersionKey /LANG=2052 "ProductVersion" "${APP_VERSION}"
VIAddVersionKey /LANG=2052 "CompanyName" "${PUBLISHER}"
VIAddVersionKey /LANG=2052 "LegalCopyright" "GPL-3.0-or-later"

!include "MUI2.nsh"
!include "FileFunc.nsh"
!include "LogicLib.nsh"
!include "Sections.nsh"
!include "nsDialogs.nsh"

!define MUI_ICON "${APP_ICON_SOURCE}"
!define MUI_UNICON "${APP_ICON_SOURCE}"
!define MUI_ABORTWARNING
!define MUI_FINISHPAGE_NOAUTOCLOSE
!define MUI_UNFINISHPAGE_NOAUTOCLOSE

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_LICENSE "..\LICENSE"
!insertmacro MUI_PAGE_DIRECTORY
!define MUI_PAGE_HEADER_TEXT "选择安装组件"
!define MUI_PAGE_HEADER_SUBTEXT "选择要创建的快捷方式，然后点击安装。"
!define MUI_COMPONENTSPAGE_TEXT_TOP "主程序始终安装。扩展可在 RustyText 的扩展设置中另行安装。"
!define MUI_COMPONENTSPAGE_NODESC
!insertmacro MUI_PAGE_COMPONENTS
!insertmacro MUI_PAGE_INSTFILES
; Post-install preset choice on the Finish page. Shown until the preset has
; been successfully applied by the app or the user opted out ("不再提示").
!define MUI_PAGE_CUSTOMFUNCTION_SHOW PresetFinishShow
!define MUI_PAGE_CUSTOMFUNCTION_LEAVE PresetFinishLeave
!define MUI_FINISHPAGE_RUN "$INSTDIR\${APP_EXE}"
!define MUI_FINISHPAGE_RUN_TEXT "立即启动 ${APP_NAME}"
!insertmacro MUI_PAGE_FINISH

!insertmacro MUI_UNPAGE_CONFIRM
UninstPage custom un.DeleteDataPageShow un.DeleteDataPageLeave
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_UNPAGE_FINISH

!insertmacro MUI_LANGUAGE "SimpChinese"

; Unattended installs default to Start menu only, matching the wizard.
; `/AUTOSTART=1` opts in to the current-user Run entry. `/AUTOSTART=0` forces
; removal of a previous entry when upgrading. The settings page stores the
; preference, but the installer owns the actual registry entry.
Var AutostartChoice
Var PresetChoice
Var ShowPresetPage
Var PresetMode
Var PresetSkipped
Var PresetApplyRadio
Var PresetSkipRadio
Var DeleteDataChoice
Var DeleteDataCheckbox

Function ParseAutostart
  ; An explicit /AUTOSTART=0 or =1 overrides the existing state.
  StrCpy $AutostartChoice ""
  ${GetParameters} $R0
  ${GetOptions} $R0 "/AUTOSTART=" $R1
  IfErrors done_autostart
  ${If} $R1 == "0"
  ${OrIf} $R1 == "1"
    StrCpy $AutostartChoice $R1
  ${EndIf}
  done_autostart:
FunctionEnd

; Unattended installs can supply /PRESET=1 or /PRESET=0 to make the same
; decision as the Finish page radio buttons without interactive UI.
Function ParsePreset
  StrCpy $PresetChoice ""
  ${GetParameters} $R0
  ${GetOptions} $R0 "/PRESET=" $R1
  IfErrors preset_parse_done
  ${If} $R1 == "0"
  ${OrIf} $R1 == "1"
    StrCpy $PresetChoice $R1
  ${EndIf}
  preset_parse_done:
FunctionEnd

; Ask only windows belonging to the executable we're about to replace. Don't
; terminate by image name: other copies (and older TextGO apps) must survive.
!macro DefineCloseInstalledApp PREFIX
Function ${PREFIX}CloseInstalledApp
  IfFileExists "$INSTDIR\${APP_EXE}" 0 done
  GetFullPathName $R5 "$INSTDIR\${APP_EXE}"
  StrCpy $R0 0
  StrCpy $R7 "${TRAY_CLASS}"
  find_next:
    System::Call 'user32::FindWindowExW(p 0, p R0, w R7, p 0) p .R0'
    StrCmp $R0 0 done
    System::Call 'user32::GetWindowThreadProcessId(p R0, *i .R1) i .R6'
    StrCmp $R6 0 find_next
    ; SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION
    System::Call 'kernel32::OpenProcess(i 0x00101000, i 0, i R1) p .R2'
    StrCmp $R2 0 find_next
    System::Call 'kernel32::QueryFullProcessImageNameW(p R2, i 0, w .R3, *i ${NSIS_MAX_STRLEN}) i .R6'
    StrCmp $R6 0 close_unmatched
    GetFullPathName $R3 "$R3"
    StrCmp $R3 $R5 0 close_unmatched

    ; Recheck ownership, then post WM_CLOSE to the tray (its normal exit path).
    System::Call 'user32::GetWindowThreadProcessId(p R0, *i .R4) i .R6'
    StrCmp $R1 $R4 0 close_unmatched
    DetailPrint "正在退出 RustyText…"
    System::Call 'user32::PostMessageW(p R0, i 0x0010, p 0, p 0) i .R6'
    System::Call 'kernel32::WaitForSingleObject(p R2, i 8000) i .R6'
    System::Call 'kernel32::CloseHandle(p R2)'
    StrCmp $R6 0 done
    DetailPrint "RustyText 未退出，无法继续。"
    MessageBox MB_OK|MB_ICONEXCLAMATION "请从系统托盘退出 RustyText 后重试。" /SD IDOK
    SetErrorLevel 1
    Abort
  close_unmatched:
    System::Call 'kernel32::CloseHandle(p R2)'
    Goto find_next
  done:
FunctionEnd
!macroend
!insertmacro DefineCloseInstalledApp ""
!insertmacro DefineCloseInstalledApp "un."

Section "RustyText 主程序（必选）" SEC_MAIN
  SectionIn RO
  Call ParseAutostart
  Call CloseInstalledApp
  ClearErrors
  SetOutPath "$INSTDIR"
  IfErrors install_failed
  ; A process without a tray window (or permissions issue) can still prevent
  ; writing. Fail the install instead of letting Ignore leave an old EXE.
  SetOverwrite try
  File /oname=${APP_EXE} "${SOURCE_EXE}"
  IfErrors install_failed
  File /oname=${APP_ICON} "${APP_ICON_SOURCE}"
  IfErrors install_failed
  File /oname=${PRESET_FILE} "${PRESET_SOURCE}"
  IfErrors install_failed
  SetOverwrite on
  WriteUninstaller "$INSTDIR\uninstall.exe"
  IfErrors install_failed

  ; Application list identity. DisplayVersion is set from the build-time
  ; APP_VERSION, which is the same value compiled into the EXE version info.
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayName" "${APP_NAME}"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayVersion" "${APP_VERSION}"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "Publisher" "${PUBLISHER}"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayIcon" "$INSTDIR\${APP_EXE},0"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegStr HKCU "${UNINSTALL_KEY}" "QuietUninstallString" '"$INSTDIR\uninstall.exe" /S'
  WriteRegDWORD HKCU "${UNINSTALL_KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINSTALL_KEY}" "NoRepair" 1

  ; Independent URL protocol: rustytext://
  WriteRegStr HKCU "${CLASS_KEY}" "" "URL:${APP_NAME} Protocol"
  WriteRegStr HKCU "${CLASS_KEY}" "URL Protocol" ""
  WriteRegStr HKCU "${CLASS_KEY}\DefaultIcon" "" "$INSTDIR\${APP_EXE},0"
  WriteRegStr HKCU "${CLASS_KEY}\shell\open\command" "" '"$INSTDIR\${APP_EXE}" "%1"'

  ; Keep the current user's choice unless the installer received an override.
  ${If} $AutostartChoice == "0"
    DeleteRegValue HKCU "${RUN_KEY}" "${APP_NAME}"
  ${Else}
    ReadRegStr $R0 HKCU "${RUN_KEY}" "${APP_NAME}"
    ${If} $AutostartChoice == "1"
    ${OrIf} $R0 != ""
      WriteRegStr HKCU "${RUN_KEY}" "${APP_NAME}" '"$INSTDIR\${APP_EXE}" --autostart'
    ${EndIf}
  ${EndIf}

  ; Unattended installs with an explicit /PRESET= choice apply the same
  ; decision without showing the Finish page checkbox.
  StrCmp $ShowPresetPage "1" 0 preset_silent_done
  StrCmp $PresetChoice "" preset_silent_done
  Call WritePresetDecision
  preset_silent_done:

  Goto install_done

  install_failed:
    DetailPrint "无法写入 $INSTDIR。"
    MessageBox MB_OK|MB_ICONSTOP "无法写入 $INSTDIR。请确认旧版 RustyText 已退出，并检查安装目录的写入权限。" /SD IDOK
    SetErrorLevel 1
    Abort
  install_done:
SectionEnd

Section "创建开始菜单快捷方式" SEC_START_MENU
  CreateDirectory "${PROGRAMS_DIR}\${START_FOLDER}"
  CreateShortcut "${PROGRAMS_DIR}\${START_FOLDER}\${APP_NAME}.lnk" "$INSTDIR\${APP_EXE}" "" "$INSTDIR\${APP_ICON}" 0
  CreateShortcut "${PROGRAMS_DIR}\${START_FOLDER}\Uninstall ${APP_NAME}.lnk" "$INSTDIR\uninstall.exe" "" "$INSTDIR\${APP_ICON}" 0
SectionEnd

Section /o "创建桌面快捷方式" SEC_DESKTOP
  CreateShortcut "${DESKTOP_DIR}\${DESKTOP_LINK}" "$INSTDIR\${APP_EXE}" "" "$INSTDIR\${APP_ICON}" 0
SectionEnd

; Upgrades leave the old optional files in place; the application can manage
; them without requiring the user to re-download the extension.
!macro RemoveEditorJump ERROR_LABEL
  Delete "$INSTDIR\extensions\editor-jump\rustytext-editor-jump.exe"
  IfFileExists "$INSTDIR\extensions\editor-jump\rustytext-editor-jump.exe" ${ERROR_LABEL}
  Delete "$INSTDIR\extensions\editor-jump\editor-jump-v1.regex"
  IfFileExists "$INSTDIR\extensions\editor-jump\editor-jump-v1.regex" ${ERROR_LABEL}
  RMDir "$INSTDIR\extensions\editor-jump"
  RMDir "$INSTDIR\extensions"
!macroend

Section -Finalize
  SetOutPath "$INSTDIR"
  ${GetSize} "$INSTDIR" "/S=0K" $0 $1 $2
  WriteRegDWORD HKCU "${UNINSTALL_KEY}" "EstimatedSize" $0
SectionEnd

; Silent callers can opt in/out of the optional sections; wizard users
; can override these initial selections on the Components page.
!macro ShortcutOption OPTION SECTION
  ClearErrors
  ${GetOptions} $R0 "/${OPTION}=" $R1
  ${IfNot} ${Errors}
    ${If} $R1 == "1"
      !insertmacro SelectSection ${SECTION}
    ${ElseIf} $R1 == "0"
      !insertmacro UnselectSection ${SECTION}
    ${EndIf}
  ${EndIf}
!macroend

Function .onInit
  ${GetParameters} $R0
  !insertmacro ShortcutOption STARTMENUSHORTCUT ${SEC_START_MENU}
  !insertmacro ShortcutOption DESKTOPSHORTCUT ${SEC_DESKTOP}
  Call ParseAutostart
  Call ParsePreset

  ; Resolve install directory before checking for a previous installation.
  ReadRegStr $0 HKCU "${UNINSTALL_KEY}" "InstallLocation"
  StrCmp $0 "" preset_init_check
  StrCpy $INSTDIR $0

  preset_init_check:
  ReadRegStr $PresetSkipped HKCU "${UNINSTALL_KEY}" "PresetSkipped"
  StrCpy $ShowPresetPage "0"
  StrCpy $PresetMode "merge"

  ; Only a preset that has actually been loaded (marker written by the app on
  ; first launch) or an explicit opt-out suppresses the choice. Version and
  ; installation history are irrelevant.
  IfFileExists "${APPDATA_DIR}\${APP_ID}\${PRESET_APPLIED_FILE}" preset_init_done
  StrCmp $PresetSkipped "1" preset_init_done

  StrCpy $ShowPresetPage "1"
  IfFileExists "${APPDATA_DIR}\${APP_ID}\config.json" 0 preset_mode_fresh
  StrCpy $PresetMode "merge"
  Goto preset_init_done
  preset_mode_fresh:
  StrCpy $PresetMode "fresh"

  preset_init_done:
FunctionEnd

Function PresetFinishShow
  StrCmp $ShowPresetPage "1" 0 preset_finish_show_done
  ; Same column and width as MUI2's own controls (right of the 109u bitmap).
  ; The two options are mutually exclusive (radio buttons).
  ${NSD_CreateFirstRadioButton} 120u 150u 195u 16u "添加或合并预设规则"
  Pop $PresetApplyRadio
  ${NSD_Check} $PresetApplyRadio
  ${NSD_CreateAdditionalRadioButton} 120u 168u 195u 16u "不再提示"
  Pop $PresetSkipRadio
  preset_finish_show_done:
FunctionEnd

Function WritePresetDecision
  ; $PresetChoice = "1" apply the preset, "0" skip and never ask again;
  ; $PresetMode = fresh|merge (only used when applying).
  ${If} $PresetChoice == "1"
    CreateDirectory "${APPDATA_DIR}\${APP_ID}"
    CopyFiles /SILENT "$INSTDIR\${PRESET_FILE}" "${APPDATA_DIR}\${APP_ID}\${PRESET_FILE}"
    ClearErrors
    FileOpen $1 "${APPDATA_DIR}\${APP_ID}\${PRESET_REQUEST_FILE}" w
    IfErrors preset_write_failed
    FileWrite $1 '{"version":"${APP_VERSION}","mode":"$PresetMode"}'
    FileClose $1
    WriteRegStr HKCU "${UNINSTALL_KEY}" "PresetSkipped" "0"
  ${Else}
    WriteRegStr HKCU "${UNINSTALL_KEY}" "PresetSkipped" "1"
  ${EndIf}
  Return
  preset_write_failed:
    DetailPrint "无法写入预设请求，跳过预设应用。"
FunctionEnd

Function PresetFinishLeave
  StrCmp $ShowPresetPage "1" 0 preset_leave_done
  ; Silent /PRESET= arguments already populated the choice.
  StrCmp $PresetChoice "" 0 preset_leave_use_arg
  ${NSD_GetState} $PresetApplyRadio $0
  ${If} $0 == ${BST_CHECKED}
    StrCpy $PresetChoice "1"
  ${Else}
    StrCpy $PresetChoice "0"
  ${EndIf}
  preset_leave_use_arg:
  Call WritePresetDecision
  preset_leave_done:
FunctionEnd

Function un.onInit
  ; Default to keeping user data. Silent uninstalls can opt in with
  ; `/DELETE_DATA=1`; the uninstall page lets interactive users choose.
  StrCpy $DeleteDataChoice "0"
  ${GetParameters} $R0
  ${GetOptions} $R0 "/DELETE_DATA=" $R1
  IfErrors un_init_done
  StrCmp $R1 "1" un_init_delete un_init_done
  un_init_delete:
    StrCpy $DeleteDataChoice "1"
  un_init_done:
FunctionEnd

Function un.DeleteDataPageShow
  !insertmacro MUI_HEADER_TEXT "用户配置与数据" "选择卸载时是否删除 RustyText 的用户配置与数据。"
  nsDialogs::Create 1018
  Pop $0
  ${If} $0 == error
    Abort
  ${EndIf}
  ${NSD_CreateLabel} 0 0 100% 26u "卸载会删除程序文件与快捷方式。用户配置与数据默认保留，重新安装 RustyText 后可继续使用。"
  Pop $0
  ${NSD_CreateCheckbox} 0 32u 100% 16u "同时删除用户配置与数据（不可恢复）"
  Pop $DeleteDataCheckbox
  ${If} $DeleteDataChoice == "1"
    ${NSD_Check} $DeleteDataCheckbox
  ${EndIf}
  ${NSD_CreateLabel} 0 56u 100% 44u "包括设置、提示词、脚本、规则、搜索历史、日志及 API 凭据。$\r$\n位置：%APPDATA%\${APP_ID}"
  Pop $0
  nsDialogs::Show
FunctionEnd

Function un.DeleteDataPageLeave
  ${NSD_GetState} $DeleteDataCheckbox $0
  ${If} $0 == ${BST_CHECKED}
    StrCpy $DeleteDataChoice "1"
  ${Else}
    StrCpy $DeleteDataChoice "0"
  ${EndIf}
FunctionEnd

Section "Uninstall"
  Call un.CloseInstalledApp
  ; Delete only files and keys owned by this product.
  !insertmacro RemoveEditorJump uninstall_editor_failed
  Delete "$INSTDIR\${APP_EXE}"
  Delete "$INSTDIR\${APP_ICON}"
  Delete "$INSTDIR\${PRESET_FILE}"
  Delete "$INSTDIR\uninstall.exe"
  Delete "${PROGRAMS_DIR}\${START_FOLDER}\${APP_NAME}.lnk"
  Delete "${PROGRAMS_DIR}\${START_FOLDER}\Uninstall ${APP_NAME}.lnk"
  RMDir "${PROGRAMS_DIR}\${START_FOLDER}"
  Delete "${DESKTOP_DIR}\${DESKTOP_LINK}"

  DeleteRegKey HKCU "${UNINSTALL_KEY}"
  DeleteRegValue HKCU "${RUN_KEY}" "${APP_NAME}"
  DeleteRegKey HKCU "${CLASS_KEY}"

  ; Configuration is kept unless the user checks the option on the uninstall
  ; page (or passes `/DELETE_DATA=1`). Only this product's APPDATA folder is
  ; removed; never the original / Lite / shared folders.
  ${If} $DeleteDataChoice == "1"
    StrCmp "${APPDATA_DIR}" "" keep_data
    RMDir /r "${APPDATA_DIR}\${APP_ID}"
  ${EndIf}
  keep_data:

  RMDir "$INSTDIR"
  Goto uninstall_done
  uninstall_editor_failed:
    MessageBox MB_OK|MB_ICONSTOP "无法移除编辑器跳转扩展。请关闭跳转提示后重试。" /SD IDOK
    SetErrorLevel 1
    Abort
  uninstall_done:
SectionEnd
