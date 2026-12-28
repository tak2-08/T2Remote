# Removes the Virtual Display Driver again. Run elevated (works in Safe Mode too).
$log = "$PSScriptRoot\uninstall-vdd.log"
Start-Transcript -Path $log -Force | Out-Null
$devices = Get-PnpDevice -Class Display -ErrorAction SilentlyContinue | Where-Object {
    (Get-PnpDeviceProperty -InstanceId $_.InstanceId -KeyName DEVPKEY_Device_HardwareIds -ErrorAction SilentlyContinue).Data -contains 'Root\MttVDD'
}
$infs = @()
foreach ($device in $devices) {
    $infs += (Get-PnpDeviceProperty -InstanceId $device.InstanceId -KeyName DEVPKEY_Device_DriverInfPath -ErrorAction SilentlyContinue).Data
    pnputil /remove-device $device.InstanceId
}
foreach ($inf in ($infs | Where-Object { $_ -like 'oem*.inf' } | Select-Object -Unique)) {
    pnputil /delete-driver $inf /uninstall /force
}
"removed $(@($devices).Count) device(s)"
Stop-Transcript | Out-Null
