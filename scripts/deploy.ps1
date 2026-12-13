# Builds a release of StackFan and installs it to %LOCALAPPDATA%\Programs\StackFan.
# Runtime data (the log) lives in %LOCALAPPDATA%\StackFan and is never touched here.
#
# -Restart: if the installed copy is running, close it after the build succeeds,
# install, and start the new copy. Without it, deploy refuses to touch a running copy.
param([switch]$Restart)
$ErrorActionPreference = 'Stop'

$name = 'StackFan'
$root = Split-Path -Parent $PSScriptRoot
$programs = Join-Path $env:LOCALAPPDATA 'Programs'
$installDir = Join-Path $programs $name

# robocopy /MIR deletes anything in the target that isn't in the source, so make
# sure the target is exactly this project's own install folder.
if ((Split-Path -Parent $installDir) -ne $programs -or (Split-Path -Leaf $installDir) -ne $name) {
    throw "Refusing to mirror into unexpected folder: $installDir"
}

function Get-Installed {
    Get-Process -Name stackfan -ErrorAction SilentlyContinue |
        # A process that exits mid-check has no path any more.
        Where-Object { try { $_.Path -and $_.Path.StartsWith($installDir, [StringComparison]::OrdinalIgnoreCase) } catch { $false } }
}

if ((Get-Installed) -and -not $Restart) {
    throw "StackFan is running from $installDir. Exit it from its tray icon or pass -Restart, then deploy again."
}

if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
    $env:Path = "$env:USERPROFILE\.cargo\bin;$env:Path"
}

Push-Location $root
try {
    cargo build --release
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed" }
} finally {
    Pop-Location
}

# Stage only the finished program, then mirror it into the install folder.
$dist = Join-Path $root 'target\dist'
if (Test-Path $dist) { Remove-Item -LiteralPath $dist -Recurse -Force }
New-Item -ItemType Directory -Path $dist | Out-Null
Copy-Item (Join-Path $root 'target\release\stackfan.exe') $dist

# The GNU toolchain has no resource compiler, so write the icon into the staged
# exe with the Win32 resource-update API: one RT_ICON per image in the .ico plus
# the RT_GROUP_ICON directory that Explorer reads.
Add-Type -TypeDefinition @'
using System;
using System.IO;
using System.Runtime.InteropServices;

public static class IconStamp {
    [DllImport("kernel32", SetLastError = true, CharSet = CharSet.Unicode)]
    static extern IntPtr BeginUpdateResource(string file, bool deleteExisting);
    [DllImport("kernel32", SetLastError = true)]
    static extern bool UpdateResource(IntPtr update, IntPtr type, IntPtr name, ushort language, byte[] data, uint size);
    [DllImport("kernel32", SetLastError = true)]
    static extern bool EndUpdateResource(IntPtr update, bool discard);

    const int RT_ICON = 3, RT_GROUP_ICON = 14;

    public static void Apply(string exe, string ico) {
        byte[] b = File.ReadAllBytes(ico);
        int count = BitConverter.ToUInt16(b, 4);
        IntPtr h = BeginUpdateResource(exe, false);
        if (h == IntPtr.Zero) throw new System.ComponentModel.Win32Exception();
        bool ok = true;
        var group = new MemoryStream();
        var w = new BinaryWriter(group);
        w.Write((ushort)0); w.Write((ushort)1); w.Write((ushort)count);
        for (int i = 0; i < count && ok; i++) {
            int e = 6 + 16 * i;
            int size = BitConverter.ToInt32(b, e + 8), offset = BitConverter.ToInt32(b, e + 12);
            byte[] img = new byte[size];
            Array.Copy(b, offset, img, 0, size);
            ok = UpdateResource(h, (IntPtr)RT_ICON, (IntPtr)(i + 1), 0, img, (uint)size);
            // Group entry: the .ico entry's first 12 bytes, then the RT_ICON id.
            w.Write(b, e, 12);
            w.Write((ushort)(i + 1));
        }
        byte[] g = group.ToArray();
        ok = ok && UpdateResource(h, (IntPtr)RT_GROUP_ICON, (IntPtr)1, 0, g, (uint)g.Length);
        int error = Marshal.GetLastWin32Error();
        EndUpdateResource(h, !ok);
        if (!ok) throw new System.ComponentModel.Win32Exception(error);
    }
}
'@
[IconStamp]::Apply((Join-Path $dist 'stackfan.exe'), (Join-Path $root 'assets\stackfan.ico'))

$wasRunning = [bool](Get-Installed)
if ($wasRunning) {
    # Close it the way the tray's Exit does (WM_CLOSE to its hidden control window),
    # so it removes its tray icon. Force-kill only if it doesn't exit in time.
    Add-Type -Namespace StackFanDeploy -Name Win -MemberDefinition @'
[DllImport("user32", CharSet = CharSet.Unicode)] public static extern IntPtr FindWindow(string cls, string title);
[DllImport("user32")] public static extern bool PostMessage(IntPtr hwnd, uint msg, IntPtr w, IntPtr l);
'@
    # [NullString]: PowerShell would pass $null as "" and match only untitled windows.
    $control = [StackFanDeploy.Win]::FindWindow('StackFanControl', [NullString]::Value)
    if ($control -ne [IntPtr]::Zero) { [StackFanDeploy.Win]::PostMessage($control, 0x0010, [IntPtr]::Zero, [IntPtr]::Zero) | Out-Null }
    foreach ($p in Get-Installed) {
        if (-not $p.WaitForExit(5000)) { Stop-Process -Id $p.Id -Force }
    }
}

robocopy $dist $installDir /MIR /NJH /NJS /NDL /NP | Out-Null
if ($LASTEXITCODE -ge 8) { throw "robocopy failed with exit code $LASTEXITCODE" }

Write-Host "Installed $installDir\stackfan.exe"

# Start with Windows: a per-user Run entry pointing at the installed copy, never
# the build output on K:. Disabling it in Task Manager > Startup apps is stored
# separately by Windows, so redeploying doesn't turn it back on.
$runKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
Set-ItemProperty -Path $runKey -Name $name -Value "`"$installDir\stackfan.exe`""
Write-Host "Startup entry: $runKey\$name"

if ($Restart) {
    Start-Process (Join-Path $installDir 'stackfan.exe')
    Write-Host "Started StackFan"
}
# robocopy uses exit codes 1-7 for success; don't let them leak out as failure.
exit 0
