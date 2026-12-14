$ErrorActionPreference = "Stop"
$version = (Select-String -Path Cargo.toml -Pattern '^version = "([^"]+)"').Matches[0].Groups[1].Value
$msi = "Moji-$version-windows-x86_64.msi"
dotnet tool install --tool-path .wix wix --version 5.0.2
if ($LASTEXITCODE) {exit $LASTEXITCODE}
.\.wix\wix.exe build packaging/windows.wxs -arch x64 -d "Version=$version" -d "Root=$($PWD.Path)" -wx -o $msi
if ($LASTEXITCODE) {exit $LASTEXITCODE}
$result = Start-Process msiexec.exe -ArgumentList "/i $msi /qn /norestart" -PassThru -Wait
if ($result.ExitCode -ne 0) { throw "MSI install failed $($result.ExitCode)" }
$root = "$env:ProgramFiles\Moji"
if (!(Test-Path "$root\dist\index.html")) { throw "Missing frontend" }
$p = Start-Process "$root\moji-lilyco.exe" -PassThru
try {
  Start-Sleep -Seconds 8
  $p.Refresh()
  if ($p.HasExited -or $p.MainWindowHandle.ToInt64() -eq 0) { throw "Reader window not found" }
} finally {
  if (!$p.HasExited) { $p.Kill(); $p.WaitForExit() }
  $result = Start-Process msiexec.exe -ArgumentList "/x $msi /qn /norestart" -PassThru -Wait
  if ($result.ExitCode -ne 0) { throw "Uninstall failed" }
}
