; Installer of KomikDex Desktop, built by .github/workflows/release.yml:
;   ISCC /DAppVersion=1.2.3 /DIconFile=C:\...\komikdex.ico installer\komikdex.iss
; The app updates itself by running it with
;   /VERYSILENT /SUPPRESSMSGBOXES /NORESTART /RELAUNCH=1

#ifndef AppVersion
  #error Pass /DAppVersion=x.y.z
#endif
#ifndef IconFile
  #error Pass /DIconFile= with the icon the build wrote (komikdex.ico)
#endif
; Created by the app in crates/app/src/startup.rs.
#define RunningMutex "KomikDexDesktop.Running"
; These two are in crates/app/src/background.rs: a backup without a window holds
; the first, and stops as soon as the second exists.
#define BackgroundMutex "KomikDexDesktop.Background"
#define SetupMutexName "KomikDexDesktop.Setup"
#define AppExe "komikdex-desktop.exe"

[Setup]
; Never change the id: it is how an update finds the installed app.
AppId={{D4D6B352-7146-4364-9EDB-5A231548DAF7}
AppName=KomikDex
AppVersion={#AppVersion}
AppVerName=KomikDex {#AppVersion}
AppPublisher=KomikDex
AppPublisherURL=https://github.com/Alterkai/komikdex-desktop
VersionInfoVersion={#AppVersion}
VersionInfoProductVersion={#AppVersion}
; Per person, so it needs no administrator. The data is in {localappdata}\KomikDex,
; which is another folder.
PrivilegesRequired=lowest
DefaultDirName={localappdata}\Programs\KomikDex
DisableDirPage=yes
DisableProgramGroupPage=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
; An open app is waited for or asked to be closed, never closed by force: it may
; be saving.
AppMutex={#RunningMutex}
SetupMutex=KomikDexSetup.Running
CloseApplications=no
SetupIconFile={#IconFile}
UninstallDisplayIcon={app}\{#AppExe}
UninstallDisplayName=KomikDex
WizardStyle=modern
Compression=lzma2
SolidCompression=yes
OutputDir=..\target\installer
OutputBaseFilename=KomikDex-Setup-{#AppVersion}

; Inno Setup ships no Indonesian translation, so the English one is used with
; every message a person can see replaced below.
[Languages]
Name: "id"; MessagesFile: "compiler:Default.isl"

[LangOptions]
LanguageName=Bahasa Indonesia
LanguageID=$0421

[Messages]
SetupAppTitle=Pemasangan
SetupWindowTitle=Pasang %1
UninstallAppTitle=Hapus aplikasi
UninstallAppFullTitle=Hapus %1
InformationTitle=Informasi
ConfirmTitle=Konfirmasi
ErrorTitle=Ada masalah
LastErrorMessage=%1.%n%nGalat %2: %3
SetupFileCorrupt=File pemasang ini rusak. Unduh lagi, ya.
SetupFileCorruptOrWrongVer=File pemasang ini rusak. Unduh lagi, ya.
SetupAlreadyRunning=Pemasang KomikDex sudah berjalan.
WindowsVersionNotSupported=Versi Windows di komputer ini tidak didukung.
OnlyOnTheseArchitectures=KomikDex butuh Windows 64-bit.%n%n%1
WinVersionTooLowError=Butuh %1 versi %2 atau yang lebih baru.
SetupAppRunningError=%1 masih terbuka.%n%nTutup dulu, lalu klik OK. Atau klik Batal untuk keluar.
UninstallAppRunningError=%1 masih terbuka.%n%nTutup dulu, lalu klik OK. Atau klik Batal untuk keluar.
ErrorCreatingDir=Tidak bisa membuat folder "%1"
ExitSetupTitle=Keluar dari pemasangan
ExitSetupMessage=Pemasangan belum selesai. Kalau keluar sekarang, aplikasinya tidak terpasang.%n%nKeluar?
AboutSetupMenuItem=&Tentang pemasang...
AboutSetupTitle=Tentang pemasang
ButtonBack=< &Kembali
ButtonNext=&Lanjut >
ButtonInstall=&Pasang
ButtonOK=OK
ButtonCancel=Batal
ButtonYes=&Ya
ButtonNo=&Tidak
ButtonFinish=&Selesai
ClickNext=Klik Lanjut untuk meneruskan, atau Batal untuk keluar.
WizardSelectTasks=Pilihan tambahan
SelectTasksDesc=Mau sekalian yang mana?
SelectTasksLabel2=Centang yang kamu mau, lalu klik Lanjut.
WizardReady=Siap dipasang
ReadyLabel1=[name] siap dipasang di komputer kamu.
ReadyLabel2a=Klik Pasang untuk mulai, atau Kembali untuk mengubah pilihan.
ReadyLabel2b=Klik Pasang untuk mulai.
ReadyMemoTasks=Pilihan tambahan:
WizardPreparing=Menyiapkan
PreparingDesc=Menyiapkan pemasangan [name].
PreviousInstallNotCompleted=Ada pemasangan atau penghapusan sebelumnya yang belum selesai. Mulai ulang komputer, lalu jalankan pemasang ini lagi.
CannotContinue=Pemasangan tidak bisa diteruskan. Klik Batal untuk keluar.
WizardInstalling=Memasang
InstallingLabel=Tunggu sebentar, [name] sedang dipasang.
FinishedHeadingLabel=[name] sudah terpasang
FinishedLabelNoIcons=[name] sudah terpasang di komputer kamu.
FinishedLabel=Kamu bisa membuka [name] dari menu Start.
ClickFinish=Klik Selesai untuk menutup.
FinishedRestartLabel=Komputer perlu dimulai ulang supaya pemasangan [name] selesai. Mulai ulang sekarang?
FinishedRestartMessage=Komputer perlu dimulai ulang supaya pemasangan [name] selesai.%n%nMulai ulang sekarang?
YesRadio=&Ya, mulai ulang sekarang
NoRadio=&Nanti saja
SetupAborted=Pemasangan tidak selesai.%n%nBereskan masalahnya, lalu jalankan pemasang ini lagi.
AbortRetryIgnoreSelectAction=Pilih tindakan
AbortRetryIgnoreRetry=&Coba lagi
AbortRetryIgnoreIgnore=&Abaikan dan lanjutkan
AbortRetryIgnoreCancel=Batalkan pemasangan
RetryCancelSelectAction=Pilih tindakan
RetryCancelRetry=&Coba lagi
RetryCancelCancel=Batal
StatusCreateDirs=Membuat folder...
StatusExtractFiles=Menyalin file...
StatusCreateIcons=Membuat pintasan...
StatusSavingUninstall=Menyimpan info untuk hapus aplikasi...
StatusRunProgram=Menyelesaikan pemasangan...
StatusRollback=Membatalkan perubahan...
ErrorExecutingProgram=File ini tidak bisa dijalankan:%n%1
FileAbortRetryIgnoreSkipNotRecommended=&Lewati file ini (tidak disarankan)
FileAbortRetryIgnoreIgnoreNotRecommended=&Abaikan dan lanjutkan (tidak disarankan)
SourceIsCorrupted=File di dalam pemasang rusak
ExistingFileReadOnly2=File lama tidak bisa diganti karena hanya bisa dibaca.
ExistingFileReadOnlyRetry=&Buka kuncinya dan coba lagi
ExistingFileReadOnlyKeepExisting=&Pakai file lama
ErrorReadingExistingDest=File lama tidak bisa dibaca:
UninstallNotFound=File "%1" tidak ada, jadi aplikasi tidak bisa dihapus.
UninstallOpenError=File "%1" tidak bisa dibuka, jadi aplikasi tidak bisa dihapus.
ConfirmUninstall=Yakin mau menghapus %1 dari komputer ini?
UninstallStatusLabel=Tunggu sebentar, %1 sedang dihapus.
UninstalledAll=%1 sudah dihapus dari komputer kamu.
UninstalledMost=%1 sudah dihapus.%n%nAda sisa yang perlu dihapus sendiri.
UninstalledAndNeedsRestart=Komputer perlu dimulai ulang supaya %1 terhapus seluruhnya.%n%nMulai ulang sekarang?
UninstallDataCorrupted=File "%1" rusak, jadi aplikasi tidak bisa dihapus.
WizardUninstalling=Menghapus
StatusUninstalling=Menghapus %1...

[CustomMessages]
AdditionalIcons=Pintasan:
CreateDesktopIcon=Buat pintasan di &desktop
LaunchProgram=Buka %1
DeleteData=Hapus juga data KomikDex di komputer ini (daftar unggahan dan pengaturan)?%n%nPilih Tidak kalau kamu mau memasang KomikDex lagi nanti. Folder cadangan chapter tidak ikut dihapus.

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "..\target\release\{#AppExe}"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\KomikDex"; Filename: "{app}\{#AppExe}"
Name: "{autodesktop}\KomikDex"; Filename: "{app}\{#AppExe}"; Tasks: desktopicon

[Run]
; The checkbox at the end of an installation by hand.
Filename: "{app}\{#AppExe}"; Description: "{cm:LaunchProgram,KomikDex}"; Flags: nowait postinstall skipifsilent; Check: not Relaunching
; An update from inside the app.
Filename: "{app}\{#AppExe}"; Flags: nowait; Check: Relaunching

[UninstallRun]
; The task of the Windows Task Scheduler, if there is one.
Filename: "{app}\{#AppExe}"; Parameters: "--hapus-tugas"; Flags: runhidden; RunOnceId: "RemoveTask"

[Code]
var
  Installed: Boolean;

function Relaunching: Boolean;
begin
  Result := ExpandConstant('{param:RELAUNCH|0}') = '1';
end;

{ A backup without a window has to leave before its program can be replaced, and
  none may start until this process ends. }
procedure StopBackground;
var
  Tries: Integer;
begin
  CreateMutex('{#SetupMutexName}');
  Tries := 0;
  while CheckForMutexes('{#BackgroundMutex}') and (Tries < 120) do
  begin
    Sleep(500);
    Tries := Tries + 1;
  end;
end;

function InitializeUninstall: Boolean;
begin
  StopBackground;
  Result := True;
end;

{ A silent update starts while the app is still closing, so give it a minute.
  If it is still open after that, the AppMutex check ends the installation. }
function InitializeSetup: Boolean;
var
  Tries: Integer;
begin
  Tries := 0;
  while WizardSilent and CheckForMutexes('{#RunningMutex}') and (Tries < 120) do
  begin
    Sleep(500);
    Tries := Tries + 1;
  end;
  StopBackground;
  Result := True;
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep = ssPostInstall then
    Installed := True;
end;

{ The app closed itself for this update. If the update fails after that, the
  installed version is opened again. }
procedure DeinitializeSetup;
var
  Code: Integer;
  App: String;
begin
  if Installed or not Relaunching or CheckForMutexes('{#RunningMutex}') then
    Exit;
  App := ExpandConstant('{localappdata}\Programs\KomikDex\{#AppExe}');
  if FileExists(App) then
    Exec(App, '', '', SW_SHOWNORMAL, ewNoWait, Code);
end;

{ The data stays unless the person says otherwise; a silent removal keeps it. }
procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  Data: String;
begin
  if (CurUninstallStep <> usPostUninstall) or UninstallSilent then
    Exit;
  Data := ExpandConstant('{localappdata}\KomikDex');
  if DirExists(Data) and (SuppressibleMsgBox(CustomMessage('DeleteData'),
    mbConfirmation, MB_YESNO or MB_DEFBUTTON2, IDNO) = IDYES) then
  begin
    DelTree(Data, True, True, True);
    { Where the window was. }
    DelTree(ExpandConstant('{userappdata}\KomikDex Desktop'), True, True, True);
  end;
end;
