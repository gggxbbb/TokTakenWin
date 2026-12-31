Unicode true
RequestExecutionLevel user
ManifestDPIAware true
SetCompressor /SOLID lzma
SetOverwrite try
AutoCloseWindow true

!include "MUI2.nsh"
!include "LogicLib.nsh"
!include "FileFunc.nsh"
!include "nsDialogs.nsh"
!include "x64.nsh"

!define RELEASE "..\src-tauri\target\release"
!define BINARY "${RELEASE}\TokTakenWin.exe"
!getdllversion "${BINARY}" VER_
!define /ifndef VERSION "${VER_1}.${VER_2}.${VER_3}"
!define ARP "Software\Microsoft\Windows\CurrentVersion\Uninstall\TokTakenWin"
!define RUNKEY "Software\Microsoft\Windows\CurrentVersion\Run"
!define APP "$INSTDIR\TokTakenWin.exe"
!define UNINSTALLER "$INSTDIR\Uninstall.exe"
!define SHORTCUT "$SMPROGRAMS\TokTakenWin.lnk"
!define WV2 "Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}"

Name "TokTakenWin"
OutFile "${RELEASE}\TokTakenWin-${VERSION}-x64-setup.exe"
InstallDir "$LOCALAPPDATA\TokTakenWin"
VIProductVersion "${VER_1}.${VER_2}.${VER_3}.${VER_4}"
VIAddVersionKey "ProductName" "TokTakenWin"
VIAddVersionKey "ProductVersion" "${VERSION}"
VIAddVersionKey "FileDescription" "TokTakenWin 安装程序"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "LegalCopyright" "Copyright © TokTakenWin contributors"
!define MUI_ICON "..\src-tauri\icons\icon.ico"
!define MUI_UNICON "..\src-tauri\icons\icon.ico"

Var SetupMutex
Var Passive
Var AutoStart
Var ShowWindow
Var StartControl
Var WindowControl
Var Stage
Var Previous
Var HookSelection
Var HookRow
Var CodexControl
Var AgyControl
Var ClaudeControl
Var OpenCodeControl
Var PiControl
Var HookSkip

Page custom OptionsPage OptionsLeave
Page custom HooksPage HooksLeave
!insertmacro MUI_PAGE_INSTFILES
!define MUI_UNCONFIRMPAGE_TEXT_TOP "卸载将关闭 TokTakenWin，恢复原有钩子并取消开机自启。本地用量记录和设置将保留。"
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "SimpChinese"

!macro Fail Message
    DetailPrint "${Message}"
    ${If} $Passive != 1
        MessageBox MB_ICONSTOP|MB_OK "${Message}" /SD IDOK
    ${EndIf}
    SetErrorLevel 1
    Abort
!macroend

!macro InitSetup
    SetShellVarContext current
    SetRegView 64
    StrCpy $INSTDIR "$LOCALAPPDATA\TokTakenWin"
    ${IfNot} ${RunningX64}
        !insertmacro Fail "请在 64 位 Windows 上运行此安装程序。"
    ${EndIf}
!macroend

!macro LockSetup
    System::Call 'kernel32::CreateMutexW(p 0, i 0, w "Local\TokTakenWin.Setup") p .r0 ?e'
    Pop $1
    ${If} $0 P= 0
    ${OrIf} $1 == 183
        !insertmacro Fail "安装程序正在运行或无法取得安装锁。"
    ${EndIf}
    StrCpy $SetupMutex $0
!macroend

Function CheckWebView
    verify:
    ClearErrors
    ReadRegStr $0 HKLM "SOFTWARE\WOW6432Node\${WV2}" "pv"
    ${If} $0 == ""
    ${OrIf} $0 == "0.0.0.0"
        ReadRegStr $0 HKCU "Software\${WV2}" "pv"
    ${EndIf}
    ${If} $0 != ""
    ${AndIf} $0 != "0.0.0.0"
        ClearErrors
        Return
    ${EndIf}
    ${If} ${Silent}
    ${OrIf} $Passive == 1
        DetailPrint "需要 Microsoft Edge WebView2 运行时。安装 x64 常青版后请重新运行安装程序。"
        SetErrorLevel 2
        Abort
    ${EndIf}
    MessageBox MB_ICONINFORMATION|MB_YESNOCANCEL "需要 Microsoft Edge WebView2 运行时才能打开主窗口。$\r$\n$\r$\n选择“是”打开微软下载页，运行常青版引导程序。$\r$\n离线安装请选择“否”，运行已下载的 x64 常青版独立安装程序。" IDYES online IDNO offline
    Abort
    online:
    ClearErrors
    ExecShell "open" "https://developer.microsoft.com/microsoft-edge/webview2/"
    ${If} ${Errors}
        MessageBox MB_ICONEXCLAMATION|MB_OK "无法打开浏览器，请访问 https://developer.microsoft.com/microsoft-edge/webview2/ 下载运行时。"
    ${EndIf}
    offline:
    MessageBox MB_ICONINFORMATION|MB_RETRYCANCEL "请安装 WebView2 运行时，完成后选择“重试”。$\r$\n离线安装文件为 MicrosoftEdgeWebView2RuntimeInstallerX64.exe。" IDRETRY verify
    Abort
FunctionEnd

Function .onInit
    ; Tauri 使用 /P /R /UPDATE 或 /S /R /UPDATE，完成后统一恢复后台。
    ${GetParameters} $0
    ${GetOptions} $0 "/P" $1
    ${IfNot} ${Errors}
        StrCpy $Passive 1
    ${EndIf}
    ${GetOptions} $0 "/UPDATE" $1
    ${IfNot} ${Errors}
        StrCpy $Passive 1
    ${EndIf}
    !insertmacro InitSetup
    Call CheckWebView
    StrCpy $HookSelection "none"
    StrCpy $ShowWindow 0
    ${IfNot} ${Silent}
    ${AndIf} $Passive != 1
        StrCpy $ShowWindow 1
    ${EndIf}
    StrCpy $AutoStart 1
    ${If} ${FileExists} "${APP}"
        ${If} ${Silent}
        ${OrIf} $Passive == 1
            ; 静默升级保留注册表中的完整自启设置。
            StrCpy $AutoStart "keep"
        ${Else}
            ReadRegStr $0 HKCU "${RUNKEY}" "TokTakenWin"
            ${If} $0 == ""
                StrCpy $AutoStart 0
            ${EndIf}
        ${EndIf}
    ${EndIf}
FunctionEnd

Function OptionsPage
    ${If} $Passive == 1
        Abort
    ${EndIf}
    !insertmacro MUI_HEADER_TEXT "安装 TokTakenWin ${VERSION}" "仅为当前用户安装"
    nsDialogs::Create 1018
    Pop $0
    ${If} $0 == error
        !insertmacro Fail "无法创建安装选项页面。"
    ${EndIf}
    ${NSD_CreateLabel} 0 2u 100% 26u "安装位置$\r$\n$INSTDIR"
    Pop $0
    ${NSD_CreateLabel} 0 34u 100% 28u "首次启动会在本机统计历史用量。登录 TokTaken 并授权项目后，可以同步用量。"
    Pop $0
    ${NSD_CreateCheckbox} 0 72u 100% 14u "登录 Windows 时在后台启动"
    Pop $StartControl
    ${NSD_SetState} $StartControl $AutoStart
    ${NSD_CreateCheckbox} 0 94u 100% 14u "安装完成后打开主窗口"
    Pop $WindowControl
    ${NSD_SetState} $WindowControl $ShowWindow
    nsDialogs::Show
FunctionEnd

Function OptionsLeave
    ${If} $Passive == 1
        Return
    ${EndIf}
    ${NSD_GetState} $StartControl $AutoStart
    ${NSD_GetState} $WindowControl $ShowWindow
FunctionEnd

!macro DetectHook Host Label Control
    StrCpy ${Control} ""
    nsExec::ExecToStack /TIMEOUT=10000 '"$PLUGINSDIR\TokTakenWin.exe" --detect ${Host}'
    Pop $0
    Pop $1
    ${If} $0 != 0
        ${NSD_CreateLabel} 0 "$HookRowu" 100% 15u "${Label}　配置异常，请在应用内查看"
        Pop $2
        IntOp $HookRow $HookRow + 18
    ${ElseIf} $1 == "new"
    ${OrIf} $1 == "replace"
        ${If} $1 == "replace"
            StrCpy $2 "接管现有统计钩子"
        ${Else}
            StrCpy $2 "新增统计钩子"
        ${EndIf}
        ${NSD_CreateCheckbox} 0 "$HookRowu" 100% 15u "${Label}　$2"
        Pop ${Control}
        ${If} $1 == "new"
            ${NSD_SetState} ${Control} ${BST_CHECKED}
        ${EndIf}
        IntOp $HookRow $HookRow + 18
    ${EndIf}
!macroend

!macro SkipHook Control
    ${If} ${Control} != ""
        ${NSD_Uncheck} ${Control}
    ${EndIf}
!macroend

Function SkipHooks
    Pop $0
    !insertmacro SkipHook $CodexControl
    !insertmacro SkipHook $AgyControl
    !insertmacro SkipHook $ClaudeControl
    !insertmacro SkipHook $OpenCodeControl
    !insertmacro SkipHook $PiControl
FunctionEnd

Function HooksPage
    ${If} $Passive == 1
    ${OrIf} ${FileExists} "$INSTDIR\integration-backup.json"
        Abort
    ${EndIf}
    !insertmacro MUI_HEADER_TEXT "选择实时统计的应用" "仅修改勾选的应用。历史用量可单独导入。"
    InitPluginsDir
    ClearErrors
    File /oname=$PLUGINSDIR\TokTakenWin.exe "${BINARY}"
    ${If} ${Errors}
        !insertmacro Fail "无法准备应用检测程序。"
    ${EndIf}
    nsDialogs::Create 1018
    Pop $0
    ${If} $0 == error
        !insertmacro Fail "无法创建应用选择页面。"
    ${EndIf}
    StrCpy $HookRow 1
    !insertmacro DetectHook "codex" "Codex" $CodexControl
    !insertmacro DetectHook "antigravity-cli" "Antigravity 桌面版与 CLI" $AgyControl
    !insertmacro DetectHook "claude-code" "Claude Code" $ClaudeControl
    !insertmacro DetectHook "opencode" "OpenCode" $OpenCodeControl
    !insertmacro DetectHook "pi" "Pi" $PiControl
    ${If} $HookRow == 1
        ${NSD_CreateLabel} 0 2u 100% 28u "尚未检测到可配置的应用。可稍后在「同步与工具」中安装钩子。"
        Pop $0
    ${Else}
        ${NSD_CreateButton} 0 94u 66u 16u "全部取消"
        Pop $HookSkip
        ${NSD_OnClick} $HookSkip SkipHooks
    ${EndIf}
    ${NSD_CreateLabel} 0 116u 100% 27u "接管时会备份原有设置，卸载钩子时恢复。OpenClaw 需要在应用内单独授权。"
    Pop $0
    nsDialogs::Show
FunctionEnd

!macro SelectHook Host Control
    ${If} ${Control} != ""
        ${NSD_GetState} ${Control} $0
        ${If} $0 == ${BST_CHECKED}
            StrCpy $HookSelection "$HookSelection,${Host}"
        ${EndIf}
    ${EndIf}
!macroend

Function HooksLeave
    StrCpy $HookSelection "none"
    !insertmacro SelectHook "codex" $CodexControl
    !insertmacro SelectHook "antigravity-cli" $AgyControl
    !insertmacro SelectHook "claude-code" $ClaudeControl
    !insertmacro SelectHook "opencode" $OpenCodeControl
    !insertmacro SelectHook "pi" $PiControl
FunctionEnd

!macro RunCommand Argument Message
    ClearErrors
    ExecWait '"${APP}" ${Argument}' $0
    ${If} ${Errors}
    ${OrIf} $0 != 0
        !insertmacro Fail "${Message}"
    ${EndIf}
!macroend

Section "TokTakenWin"
    !insertmacro LockSetup
    ClearErrors
    SetOutPath "$INSTDIR"
    ${If} ${Errors}
        !insertmacro Fail "无法创建安装目录。"
    ${EndIf}
    GetTempFileName $Stage "$INSTDIR"
    ${If} ${Errors}
        !insertmacro Fail "无法在安装目录中创建文件。"
    ${EndIf}
    Rename "$Stage" "$Stage.exe"
    ${If} ${Errors}
        Delete "$Stage"
        !insertmacro Fail "无法准备新版本程序。"
    ${EndIf}
    StrCpy $Stage "$Stage.exe"
    File /oname=$Stage "${BINARY}"
    ${If} ${Errors}
        Delete "$Stage"
        !insertmacro Fail "无法写入程序文件。"
    ${EndIf}
    StrCpy $Previous ""
    ${If} ${FileExists} "${APP}"
        DetailPrint "正在等待后台退出…"
        ClearErrors
        ExecWait '"${APP}" --shutdown' $0
        ${If} ${Errors}
        ${OrIf} $0 != 0
            Delete "$Stage"
            !insertmacro Fail "无法关闭正在运行的 TokTakenWin。"
        ${EndIf}
        GetTempFileName $Previous "$INSTDIR"
        ${If} ${Errors}
            Delete "$Stage"
            !insertmacro Fail "无法创建旧版本备份。"
        ${EndIf}
        Delete "$Previous"
        System::Call 'kernel32::ReplaceFileW(w "${APP}", w "$Stage", w "$Previous", i 0, p 0, p 0) i .r0'
        ${If} $0 == 0
            ${IfNot} ${FileExists} "${APP}"
                Rename "$Previous" "${APP}"
            ${EndIf}
            Delete "$Stage"
            !insertmacro Fail "无法替换程序文件。请关闭正在使用它的应用后重试。"
        ${EndIf}
    ${Else}
        ClearErrors
        Rename "$Stage" "${APP}"
        ${If} ${Errors}
            Delete "$Stage"
            !insertmacro Fail "无法安装 TokTakenWin.exe。"
        ${EndIf}
    ${EndIf}

    ClearErrors
    ExecWait '"${APP}" --install --select $HookSelection' $0
    ${If} ${Errors}
    ${OrIf} $0 != 0
        ${If} $Previous != ""
            System::Call 'kernel32::MoveFileExW(w "$Previous", w "${APP}", i 9) i .r0'
            ${If} $0 == 0
                !insertmacro Fail "钩子安装失败，旧版程序保存在 $Previous。"
            ${EndIf}
        ${Else}
            Delete "${APP}"
        ${EndIf}
        !insertmacro Fail "无法接管用量统计钩子，请检查各应用的钩子配置。"
    ${EndIf}
    ${If} $Previous != ""
        Delete "$Previous"
    ${EndIf}
    ClearErrors
    File /oname=ttw.exe "${RELEASE}\ttw.exe"
    ${If} ${Errors}
        !insertmacro Fail "无法写入命令行程序。"
    ${EndIf}
    WriteUninstaller "${UNINSTALLER}"
    CreateShortcut "${SHORTCUT}" "${APP}"
    WriteRegStr HKCU "${ARP}" "DisplayName" "TokTakenWin"
    WriteRegStr HKCU "${ARP}" "DisplayVersion" "${VERSION}"
    WriteRegStr HKCU "${ARP}" "Publisher" "gggxbbb"
    WriteRegStr HKCU "${ARP}" "DisplayIcon" '"${APP}",0'
    WriteRegStr HKCU "${ARP}" "InstallLocation" "$INSTDIR"
    WriteRegStr HKCU "${ARP}" "UninstallString" '"${UNINSTALLER}"'
    WriteRegStr HKCU "${ARP}" "QuietUninstallString" '"${UNINSTALLER}" /S'
    WriteRegDWORD HKCU "${ARP}" "NoModify" 1
    WriteRegDWORD HKCU "${ARP}" "NoRepair" 1
    ${If} ${Errors}
        !insertmacro Fail "写入开始菜单或卸载信息失败。"
    ${EndIf}
    ${If} $AutoStart == 1
        !insertmacro RunCommand "--enable-autostart" "无法设置开机自启。"
    ${ElseIf} $AutoStart == 0
        !insertmacro RunCommand "--disable-autostart" "无法取消开机自启。"
    ${EndIf}
    System::Call 'kernel32::CloseHandle(p $SetupMutex) i .r0'
    ${If} $0 == 0
        !insertmacro Fail "无法释放安装锁。"
    ${EndIf}
    ClearErrors
    ${If} $ShowWindow == 1
        Exec '"${APP}"'
    ${Else}
        Exec '"${APP}" --background'
    ${EndIf}
    ${If} ${Errors}
        !insertmacro Fail "无法启动 TokTakenWin。"
    ${EndIf}
SectionEnd

Function un.onInit
    !insertmacro InitSetup
FunctionEnd

Section "Uninstall"
    !insertmacro LockSetup
    !insertmacro RunCommand "--shutdown" "无法关闭正在运行的 TokTakenWin。"
    !insertmacro RunCommand "--restore" "恢复原有钩子失败，已保留程序和备份以便重试。"
    !insertmacro RunCommand "--disable-autostart" "无法取消开机自启。"
    ClearErrors
    Delete "${APP}"
    ${If} ${Errors}
        !insertmacro Fail "无法删除程序文件，请关闭正在使用它的应用后重试。"
    ${EndIf}
    Delete "${SHORTCUT}"
    Delete "$INSTDIR\ttw.exe"
    DeleteRegKey HKCU "${ARP}"
    Delete "${UNINSTALLER}"
SectionEnd
