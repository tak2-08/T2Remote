# Installs ViGEmBus (https://github.com/nefarius/ViGEmBus, BSD-3-Clause), the
# driver that lets T2Remote's on-screen pad appear as an Xbox controller.
# Needs administrator rights.
#
# The installer is the pinned official release, checked by hash and signature,
# and kept where only administrators can write until it has run.
$ErrorActionPreference = 'Stop'
$env:PSModulePath = "$PSHOME\Modules;$([Environment]::GetFolderPath('ProgramFiles'))\WindowsPowerShell\Modules"
$windows = [Environment]::GetFolderPath('Windows')
$icacls = "$([Environment]::SystemDirectory)\icacls.exe"
$work = Join-Path $windows "Temp\t2remote-pad-$([guid]::NewGuid())"
$code = 1
try {
    New-Item -ItemType Directory $work | Out-Null
    & $icacls $work /inheritance:r /grant:r '*S-1-5-32-544:(OI)(CI)F' '*S-1-5-18:(OI)(CI)F' /q | Out-Null
    if ($LASTEXITCODE -ne 0) { throw 'could not protect the work folder' }
    $env:TEMP = $work
    $env:TMP = $work

    $url = 'https://github.com/nefarius/ViGEmBus/releases/download/v1.22.0/ViGEmBus_1.22.0_x64_x86_arm64.exe'
    $sha256 = '89220A7865076B342892F98865F3499FB7C4CFD673159E89D352C360FD014C6A'
    [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
    $ProgressPreference = 'SilentlyContinue'
    $setup = "$work\ViGEmBus.exe"
    Invoke-WebRequest -UseBasicParsing $url -OutFile $setup
    $actual = (Get-FileHash $setup -Algorithm SHA256).Hash
    if ($actual -ne $sha256) { throw "downloaded driver does not match the expected hash: $actual" }
    $signature = Get-AuthenticodeSignature $setup
    if ($signature.Status -ne 'Valid') { throw "the installer's signature is not valid: $($signature.Status)" }

    $run = Start-Process $setup -ArgumentList '/exenoui', '/qn', '/norestart' -Wait -PassThru
    # 3010: installed, a restart is recommended.
    if ($run.ExitCode -notin 0, 3010) { throw "the installer ended with $($run.ExitCode)" }
    $code = 0
} catch {
    $note = "$windows\Temp\t2remote-gamepad.log"
    $text = [Text.Encoding]::UTF8.GetBytes("$(Get-Date -Format o) $($_.Exception.Message)")
    try {
        # Delete removes a planted link itself, and CreateNew never follows one.
        [IO.File]::Delete($note)
        $file = [IO.File]::Open($note, [IO.FileMode]::CreateNew)
        try { $file.Write($text, 0, $text.Length) } finally { $file.Close() }
    } catch {}
} finally {
    Remove-Item -LiteralPath $work -Recurse -Force -ErrorAction SilentlyContinue
}
exit $code
