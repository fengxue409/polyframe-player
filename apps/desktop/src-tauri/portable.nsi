Unicode true
RequestExecutionLevel user
SilentInstall silent
SetCompressor /SOLID lzma
Name "PolyFrame Player"
OutFile "${OUTPUT}"
Icon "..\build\icon.ico"
!include "FileFunc.nsh"
!include "LogicLib.nsh"

Section
  System::Call 'Kernel32::CreateMutexW(p 0, i 0, w "Local\PolyFrame.Player.Portable") p.r2 ?e'
  Pop $3
  ${If} $3 = 183
    FindWindow $4 "" "PolyFrame Player"
    ${If} $4 != 0
      System::Call 'User32::ShowWindow(p r4, i 9)'
      System::Call 'User32::SetForegroundWindow(p r4)'
    ${EndIf}
    Quit
  ${EndIf}
  InitPluginsDir
  SetOutPath "$PLUGINSDIR"
  File "${PAYLOAD}\PolyFrame Player.exe"
  SetOutPath "$PLUGINSDIR\pf-core"
  File "${PAYLOAD}\pf-core\pf-core.exe"
  File "${PAYLOAD}\pf-core\pf-update-helper.exe"
  File "${PAYLOAD}\pf-core\libmpv-2.dll"
  System::Call 'Kernel32::SetEnvironmentVariableW(w "PORTABLE_EXECUTABLE_FILE", w "$EXEPATH")'
  SetOutPath "$PLUGINSDIR"
  ${GetParameters} $0
  ExecWait '"$PLUGINSDIR\PolyFrame Player.exe" $0' $1
  SetErrorLevel $1
  SetOutPath "$TEMP"
SectionEnd
