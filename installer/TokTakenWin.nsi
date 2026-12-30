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

Page custom OptionsPage OptionsLeave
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
    StrCpy $ShowWindow 0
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
    ${NSD_CreateLabel} 0 34u 100% 28u "安装将接管已有的用量统计钩子。安装完成后，TokTakenWin 将在后台运行。"
    Pop $0
    ${NSD_CreateCheckbox} 0 72u 100% 14u "登录 Windows 时在后台启动"
    Pop $StartControl
    ${NSD_SetState} $StartControl $AutoStart
    ${NSD_CreateCheckbox} 0 94u 100% 14u "安装完成后打开主窗口"
    Pop $WindowControl
    ${NSD_SetState} $WindowControl ${BST_CHECKED}
    nsDialogs::Show
FunctionEnd

Function OptionsLeave
    ${If} $Passive == 1
        Return
    ${EndIf}
    ${NSD_GetState} $StartControl $AutoStart
    ${NSD_GetState} $WindowControl $ShowWindow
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
        ExecWait '"$Stage" --shutdown' $0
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
    ExecWait '"${APP}" --install' $0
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
