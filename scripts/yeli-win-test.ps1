Add-Type @'
using System;
using System.Runtime.InteropServices;
public class Win32H {
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
  [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
  [DllImport("user32.dll")] public static extern void mouse_event(uint flags, uint dx, uint dy, uint data, UIntPtr extra);
  public struct RECT { public int Left, Top, Right, Bottom; }
}
'@
$p = Get-Process yeli -ErrorAction SilentlyContinue | Where-Object { $_.MainWindowHandle -ne 0 } | Select-Object -First 1
if (-not $p) { Write-Output 'NO_WINDOW'; exit 1 }
$h = $p.MainWindowHandle
$r = New-Object Win32H+RECT
[Win32H]::GetWindowRect($h, [ref]$r) | Out-Null
Write-Output "RECT $($r.Left),$($r.Top),$($r.Right),$($r.Bottom)"

if ($args.Count -ge 2) {
  $x = [int]$args[0]; $y = [int]$args[1]
  [Win32H]::SetForegroundWindow($h) | Out-Null
  Start-Sleep -Milliseconds 300
  [Win32H]::SetCursorPos($x, $y) | Out-Null
  Start-Sleep -Milliseconds 200
  [Win32H]::mouse_event(2, 0, 0, 0, [UIntPtr]::Zero)  # left down
  [Win32H]::mouse_event(4, 0, 0, 0, [UIntPtr]::Zero)  # left up
  Write-Output "CLICKED $x,$y"
}
