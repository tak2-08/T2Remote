# Installs the Virtual Display Driver (https://github.com/VirtualDrivers/Virtual-Display-Driver, MIT)
# that T2Remote's "second monitor" mode uses. Needs administrator rights.
#
# Nothing from a folder that a normal user can change is used: the driver is a
# pinned release checked by hash, unpacked where only administrators can write,
# and the settings folder it reads is closed to other users.
$ErrorActionPreference = 'Stop'
$env:PSModulePath = "$PSHOME\Modules;$([Environment]::GetFolderPath('ProgramFiles'))\WindowsPowerShell\Modules"
$windows = [Environment]::GetFolderPath('Windows')
$system = [Environment]::SystemDirectory
$icacls = "$system\icacls.exe"
$work = Join-Path $windows "Temp\t2remote-vdd-$([guid]::NewGuid())"
$settings = "$(Split-Path $windows -Qualifier)\VirtualDisplayDriver"
$code = 1

function Test-Link([string]$path) {
    $item = Get-Item -LiteralPath $path -Force -ErrorAction SilentlyContinue
    $item -and ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)
}

try {
    New-Item -ItemType Directory $work | Out-Null
    & $icacls $work /inheritance:r /grant:r '*S-1-5-32-544:(OI)(CI)F' '*S-1-5-18:(OI)(CI)F' /q | Out-Null
    $env:TEMP = $work
    $env:TMP = $work

    # The settings folder the driver reads. By default any signed-in user could
    # change it, or replace it with a link that redirects an administrator's write.
    if (Test-Link $settings) { [IO.Directory]::Delete($settings) }
    New-Item -ItemType Directory -Force $settings | Out-Null
    # Whoever made the folder may have given themselves rights: take ownership,
    # drop every explicit entry, then allow only what is needed.
    foreach ($arguments in @(
            , @('/setowner', '*S-1-5-32-544')
            , @('/reset')
            , @('/inheritance:r', '/grant:r', '*S-1-5-32-544:(OI)(CI)F', '*S-1-5-18:(OI)(CI)F', '*S-1-5-19:(OI)(CI)M', '*S-1-5-11:(OI)(CI)RX'))) {
        & $icacls $settings @arguments /q | Out-Null
        if ($LASTEXITCODE -ne 0) { throw 'could not protect the settings folder' }
    }
    foreach ($item in Get-ChildItem -LiteralPath $settings -Force) {
        if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) {
            if ($item.PSIsContainer) { [IO.Directory]::Delete($item.FullName) } else { [IO.File]::Delete($item.FullName) }
        } else {
            & $icacls $item.FullName /setowner '*S-1-5-32-544' /q | Out-Null
            & $icacls $item.FullName /reset /q | Out-Null
        }
    }
    Start-Transcript -Path "$settings\t2remote-install.log" -Force | Out-Null

    $url = 'https://github.com/VirtualDrivers/Virtual-Display-Driver/releases/download/26.12.3/VirtualDisplayDriver-x64.Driver.Only.zip'
    $sha256 = '9238068C6288E05445381E7BFB111D71E1A554D44F5F9293D5156D181C83C066'
    [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
    $ProgressPreference = 'SilentlyContinue'
    Invoke-WebRequest -UseBasicParsing $url -OutFile "$work\vdd.zip"
    $actual = (Get-FileHash "$work\vdd.zip" -Algorithm SHA256).Hash
    if ($actual -ne $sha256) { throw "downloaded driver does not match the expected hash: $actual" }
    Expand-Archive "$work\vdd.zip" "$work\files"
    $driver = Split-Path (Get-ChildItem "$work\files" -Recurse -Filter MttVDD.inf | Select-Object -First 1).FullName
    foreach ($name in 'MttVDD.cat', 'MttVDD.dll') {
        $signature = Get-AuthenticodeSignature (Join-Path $driver $name)
        if ($signature.Status -ne 'Valid' -or $signature.SignerCertificate.Subject -notmatch 'SignPath Foundation') {
            throw "$name is not signed as expected: $($signature.Status)"
        }
    }

    # Settings: one monitor, plus tablet-shaped resolutions.
    if (Test-Path "$settings\vdd_settings.xml") {
        Move-Item "$settings\vdd_settings.xml" "$settings\vdd_settings.xml.before-t2remote" -Force
    }
    [xml]$xml = Get-Content (Join-Path $driver 'vdd_settings.xml') -Raw
    $root = $xml.vdd_settings
    foreach ($node in @($root.global.SelectNodes('g_refresh_rate'))) {
        if ($node.InnerText -notin '60', '120') { [void]$root.global.RemoveChild($node) }
    }
    $modes = '1280x800', '1440x900', '1600x1000', '1920x1200', '2560x1600',
             '1600x1112', '1770x1230', '1792x1250', '2360x1640', '2388x1668',
             '1700x1116', '1440x1080', '1600x1200', '2048x1536', '1920x1280', '2000x1200',
             '1200x1920', '1230x1770', '1536x2048', '1600x2560'
    foreach ($mode in $modes) {
        $width, $height = $mode -split 'x'
        $node = $xml.CreateElement('resolution')
        foreach ($pair in @(@('width', $width), @('height', $height), @('refresh_rate', '60'))) {
            $child = $xml.CreateElement($pair[0]); $child.InnerText = $pair[1]; [void]$node.AppendChild($child)
        }
        [void]$root.resolutions.AppendChild($node)
    }
    $xml.Save("$settings\vdd_settings.xml")

    $inf = Join-Path $driver 'MttVDD.inf'
    & "$system\pnputil.exe" /add-driver $inf /install

    $existing = Get-PnpDevice -Class Display -ErrorAction SilentlyContinue |
        Where-Object { (Get-PnpDeviceProperty -InstanceId $_.InstanceId -KeyName DEVPKEY_Device_HardwareIds -ErrorAction SilentlyContinue).Data -contains 'Root\MttVDD' }
    if (-not $existing) {
        # pnputil cannot create a root-enumerated device; do what "devcon install" does.
        Add-Type -TypeDefinition @'
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
public static class RootDevice {
    [StructLayout(LayoutKind.Sequential)] struct DevInfo { public int cbSize; public Guid Class; public int DevInst; public IntPtr Reserved; }
    [DllImport("setupapi.dll", SetLastError=true)] static extern IntPtr SetupDiCreateDeviceInfoList(ref Guid cls, IntPtr parent);
    [DllImport("setupapi.dll", SetLastError=true, CharSet=CharSet.Unicode)] static extern bool SetupDiCreateDeviceInfoW(IntPtr set, string name, ref Guid cls, string description, IntPtr parent, int flags, ref DevInfo data);
    [DllImport("setupapi.dll", SetLastError=true)] static extern bool SetupDiSetDeviceRegistryPropertyW(IntPtr set, ref DevInfo data, int property, byte[] buffer, int size);
    [DllImport("setupapi.dll", SetLastError=true)] static extern bool SetupDiCallClassInstaller(int function, IntPtr set, ref DevInfo data);
    [DllImport("setupapi.dll")] static extern bool SetupDiDestroyDeviceInfoList(IntPtr set);
    [DllImport("newdev.dll", SetLastError=true, CharSet=CharSet.Unicode)] static extern bool UpdateDriverForPlugAndPlayDevicesW(IntPtr parent, string hardwareId, string inf, int flags, out bool reboot);
    static void Check(bool ok, string what) { if (!ok) throw new Win32Exception(Marshal.GetLastWin32Error(), what); }
    public static bool Create(string hardwareId, string inf) {
        Guid display = new Guid("4d36e968-e325-11ce-bfc1-08002be10318");
        IntPtr set = SetupDiCreateDeviceInfoList(ref display, IntPtr.Zero);
        Check(set != new IntPtr(-1), "create list");
        try {
            DevInfo data = new DevInfo(); data.cbSize = Marshal.SizeOf(typeof(DevInfo));
            Check(SetupDiCreateDeviceInfoW(set, "Display", ref display, null, IntPtr.Zero, 1, ref data), "create device");
            byte[] ids = System.Text.Encoding.Unicode.GetBytes(hardwareId + "\0\0");
            Check(SetupDiSetDeviceRegistryPropertyW(set, ref data, 1, ids, ids.Length), "set hardware id");
            Check(SetupDiCallClassInstaller(0x19, set, ref data), "register device");
        } finally { SetupDiDestroyDeviceInfoList(set); }
        bool reboot;
        Check(UpdateDriverForPlugAndPlayDevicesW(IntPtr.Zero, hardwareId, inf, 1, out reboot), "install driver");
        return reboot;
    }
}
'@
        $reboot = [RootDevice]::Create('Root\MttVDD', $inf)
        "device created, reboot needed: $reboot"
    } else {
        "device already present: $($existing.InstanceId)"
    }
    'RESULT ok'
    $code = 0
} catch {
    "RESULT failed: $($_.Exception.Message)"
} finally {
    try { Stop-Transcript | Out-Null } catch {}
    Remove-Item -LiteralPath $work -Recurse -Force -ErrorAction SilentlyContinue
}
exit $code
