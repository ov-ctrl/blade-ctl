$services = @(
    "HapticService",
    "Razer Chroma SDK Diagnostic Service",
    "Razer Chroma SDK Server",
    "Razer Chroma SDK Service",
    "Razer Chroma Stream Server",
    "Razer Elevation Service",
    "Razer Game Manager Service 3",
    "RazerExperienceService",
    "RGS",
    "RzActionSvc",
    "WYVRN Service"
)

foreach ($svc in $services) {
    Write-Host "Disabling & stopping: $svc"
    sc.exe config "$svc" start= disabled | Out-Null
    sc.exe stop "$svc" | Out-Null
}

Start-Sleep -Seconds 2

# Kill any leftover Razer service host processes
$procs = @(
    "RazerExperienceService",
    "RazerChromaSDKService",
    "RzChromaSDKServer",
    "RzChromaSDKServiceHost",
    "RzChromaStreamServer",
    "RzDiagnostic",
    "RazerCentralService",
    "GameManagerService3",
    "RGS",
    "WYVRNService",
    "HapticService",
    "RzSDKService",
    "RzSDKServer"
)

foreach ($p in $procs) {
    Get-Process -Name "$p*" -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
}

# Also kill any remaining process whose path is under Program Files\Razer or Program Files (x86)\Razer (except RazerAxon if user uses it)
Get-Process -ErrorAction SilentlyContinue | Where-Object {
    $_.Path -and ($_.Path -match '\\Razer\\|\\Razer Chroma SDK\\') -and ($_.Name -notmatch 'Axon')
} | Stop-Process -Force -ErrorAction SilentlyContinue

Write-Host "Done!"
