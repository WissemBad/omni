; Inno Setup script: iscc /DAppVersion=2.0.0 packaging\omni.iss  ->  dist\Omni-Setup-2.0.0.exe (from dist\Omni)
#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif

[Setup]
AppId={{6F0B2A3E-7C41-4D8B-9A55-0B1E5C2D7A91}
AppName=Omni
AppVersion={#AppVersion}
AppPublisher=Wissem's Industries
AppPublisherURL=https://github.com/WissemBad/omni
DefaultDirName={localappdata}\Programs\Omni
DefaultGroupName=Omni
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir=..\dist
OutputBaseFilename=Omni-Setup-{#AppVersion}
SetupIconFile=..\crates\app\icons\icon.ico
UninstallDisplayIcon={app}\Omni.exe
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
DisableProgramGroupPage=yes
ChangesAssociations=yes

[Languages]
Name: "french"; MessagesFile: "compiler:Languages\French.isl"
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"
Name: "associate"; Description: "{cm:AssociateModels}"; GroupDescription: "{cm:Files}"; Flags: unchecked

[CustomMessages]
french.Files=Fichiers :
english.Files=Files:
french.AssociateModels=Ouvrir les modèles .mdl et les paquets .gma avec Omni (double-clic)
english.AssociateModels=Open .mdl models and .gma packages with Omni (double-click)

[InstallDelete]
; what the previous version installed: Python and its libraries (1.x), the files of the interface (their names change)
Type: filesandordirs; Name: "{app}\_internal"
Type: filesandordirs; Name: "{app}\web"

[Files]
Source: "..\dist\Omni\*"; DestDir: "{app}"; Flags: recursesubdirs createallsubdirs ignoreversion

[Icons]
; the AppUserModelID is the one of crates\app\src\toast.rs: Windows shows the notifications under it
Name: "{autoprograms}\Omni"; Filename: "{app}\Omni.exe"; AppUserModelID: "WissemIndustries.Omni"
Name: "{autodesktop}\Omni"; Filename: "{app}\Omni.exe"; AppUserModelID: "WissemIndustries.Omni"; Tasks: desktopicon

[Registry]
; omni is always in the "Open with" list; it opens these files on a double-click only when asked to
Root: HKCU; Subkey: "Software\Classes\Omni.Model"; ValueType: string; ValueData: "Modèle Source"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\Omni.Model\DefaultIcon"; ValueType: string; ValueData: "{app}\Omni.exe,0"
Root: HKCU; Subkey: "Software\Classes\Omni.Model\shell\open\command"; ValueType: string; ValueData: """{app}\Omni.exe"" ""%1"""
Root: HKCU; Subkey: "Software\Classes\Omni.Addon"; ValueType: string; ValueData: "Addon Garry’s Mod"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\Omni.Addon\DefaultIcon"; ValueType: string; ValueData: "{app}\Omni.exe,0"
Root: HKCU; Subkey: "Software\Classes\Omni.Addon\shell\open\command"; ValueType: string; ValueData: """{app}\Omni.exe"" ""%1"""
Root: HKCU; Subkey: "Software\Classes\.mdl\OpenWithProgids"; ValueType: string; ValueName: "Omni.Model"; Flags: uninsdeletevalue
Root: HKCU; Subkey: "Software\Classes\.gma\OpenWithProgids"; ValueType: string; ValueName: "Omni.Addon"; Flags: uninsdeletevalue
Root: HKCU; Subkey: "Software\Classes\.mdl"; ValueType: string; ValueData: "Omni.Model"; Flags: uninsdeletevalue; Tasks: associate
Root: HKCU; Subkey: "Software\Classes\.gma"; ValueType: string; ValueData: "Omni.Addon"; Flags: uninsdeletevalue; Tasks: associate
Root: HKCU; Subkey: "Software\Classes\AppUserModelId\WissemIndustries.Omni"; ValueType: none; Flags: uninsdeletekey

[Run]
; the window is Edge WebView2 (preinstalled on Windows 11): fetch Microsoft's bootstrapper when it is missing
Filename: "{tmp}\MicrosoftEdgeWebview2Setup.exe"; Parameters: "/silent /install"; StatusMsg: "Installation de Microsoft Edge WebView2…"; Check: HasBootstrapper; Flags: waituntilterminated
Filename: "{app}\Omni.exe"; Description: "{cm:LaunchProgram,Omni}"; Flags: nowait postinstall skipifsilent
; an update runs this installer silently and asks for omni to come back
Filename: "{app}\Omni.exe"; Flags: nowait; Check: IsUpdate

; The Omni folder (Documents\Omni: exports, settings) is left in place on uninstall.

[Code]
const
  WebView2Client = 'SOFTWARE\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}';

function WebView2Installed(): Boolean;
var
  Version: String;
begin
  Result := (RegQueryStringValue(HKLM, 'SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}', 'pv', Version) or
             RegQueryStringValue(HKCU, WebView2Client, 'pv', Version) or
             RegQueryStringValue(HKLM, WebView2Client, 'pv', Version)) and (Version <> '') and (Version <> '0.0.0.0');
end;

function NeedsWebView2(): Boolean;
begin
  Result := not WebView2Installed();
end;

function HasBootstrapper(): Boolean;
begin
  Result := FileExists(ExpandConstant('{tmp}\MicrosoftEdgeWebview2Setup.exe'));
end;

{ omni updates itself with /SILENT /CLOSEAPPLICATIONS /RESTARTAPPLICATIONS }
function IsUpdate(): Boolean;
var
  I: Integer;
begin
  Result := False;
  for I := 1 to ParamCount do
    if CompareText(ParamStr(I), '/RESTARTAPPLICATIONS') = 0 then
      Result := WizardSilent();
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if (CurStep = ssInstall) and NeedsWebView2() then
  begin
    try
      DownloadTemporaryFile('https://go.microsoft.com/fwlink/p/?LinkId=2124703', 'MicrosoftEdgeWebview2Setup.exe', '', nil);
    except
      Log('WebView2 bootstrapper download failed: ' + GetExceptionMessage);
    end;
  end;
end;
