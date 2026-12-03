#ifndef ReleaseVersion
  #define ReleaseVersion "0.1.1"
#endif

[Setup]
AppId={{112E503B-ADE2-470C-8C11-F610D64D62AE}
AppName=거래처 원장 대조
AppVersion={#ReleaseVersion}
AppPublisher=Ledger Review
AppPublisherURL=https://github.com/BN8624/ledger
DefaultDirName={localappdata}\Programs\Ledger Review
DefaultGroupName=거래처 원장 대조
PrivilegesRequired=lowest
DisableProgramGroupPage=yes
CloseApplications=yes
WizardStyle=modern
MinVersion=10.0.17763
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir=..\dist
OutputBaseFilename=ledger-review-windows-x64-setup
UninstallDisplayIcon={app}\ledger-review.exe
SolidCompression=yes

[Languages]
Name: "korean"; MessagesFile: "compiler:Languages\Korean.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; Flags: unchecked

[Files]
Source: "..\target\release\ledger-review.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\target\windows-package\MicrosoftEdgeWebview2Setup.exe"; Flags: dontcopy

[Icons]
Name: "{autoprograms}\거래처 원장 대조"; Filename: "{app}\ledger-review.exe"; WorkingDir: "{app}"
Name: "{autodesktop}\거래처 원장 대조"; Filename: "{app}\ledger-review.exe"; WorkingDir: "{app}"; Tasks: desktopicon

[Run]
Filename: "{app}\ledger-review.exe"; Description: "{cm:LaunchProgram,거래처 원장 대조}"; Flags: nowait postinstall skipifsilent

[Code]
const
  RuntimeKey = 'SOFTWARE\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}';

function HasVersion(Root: Integer): Boolean;
var
  Version: String;
begin
  Result := RegQueryStringValue(Root, RuntimeKey, 'pv', Version)
    and (Version <> '') and (Version <> '0.0.0.0');
end;

function HasWebView2(): Boolean;
begin
  Result := HasVersion(HKLM32) or HasVersion(HKLM64) or HasVersion(HKCU);
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  ExitCode: Integer;
begin
  Result := '';
  if HasWebView2() then
    Exit;

  ExtractTemporaryFile('MicrosoftEdgeWebview2Setup.exe');
  if not Exec(
    ExpandConstant('{tmp}\MicrosoftEdgeWebview2Setup.exe'),
    '/silent /install', '', SW_HIDE, ewWaitUntilTerminated, ExitCode
  ) then begin
    Result := 'Microsoft Edge WebView2 Runtime 설치를 시작할 수 없습니다.';
    Exit;
  end;

  if (ExitCode <> 0) and not HasWebView2() then
    Result := 'Microsoft Edge WebView2 Runtime을 설치할 수 없습니다. 인터넷 연결을 확인한 뒤 다시 시도하세요. (코드 '
      + IntToStr(ExitCode) + ')'
  else if not HasWebView2() then
    Result := 'Microsoft Edge WebView2 Runtime 설치가 확인되지 않습니다. 설치를 완료한 뒤 다시 시도하세요.';
end;
