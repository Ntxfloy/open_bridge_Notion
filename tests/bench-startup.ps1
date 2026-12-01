[CmdletBinding()]
param([string]$Executable = (Join-Path $PSScriptRoot '..\windows-x64\OpenNotionBridge-Rust.exe'),[ValidateRange(1,20)][int]$Count=5)
$ErrorActionPreference='Stop'
$utf=New-Object Text.UTF8Encoding($false)
$root=[IO.Path]::Combine([IO.Path]::GetTempPath(),('onb-native-smoke-'+[Guid]::NewGuid().ToString('N')))
[void][IO.Directory]::CreateDirectory($root)
try {
    $exe=Join-Path $root 'OpenNotionBridge-Rust.exe';[IO.File]::Copy((Resolve-Path -LiteralPath $Executable).Path,$exe,$false)
    $workspace=Join-Path $root 'workspace';[void][IO.Directory]::CreateDirectory($workspace)
    $times=@()
    for($i=0;$i -lt $Count;$i++) {
        $a=New-Object Net.Sockets.TcpListener([Net.IPAddress]::Loopback,0);$b=New-Object Net.Sockets.TcpListener([Net.IPAddress]::Loopback,0)
        try {$a.Start();$b.Start();$mcp=$a.LocalEndpoint.Port;$dashboard=$b.LocalEndpoint.Port}finally{$a.Stop();$b.Stop()}
        $cfg=Join-Path $root ('qa-'+$i+'.json')
        $settings=@{workspaces=@{qa=$workspace};default_workspace='qa';mode='safe';kompas_live=$false;tunnel_mode='none';open_dashboard_on_start=$false;token=[Guid]::NewGuid().ToString('N');mcp_port=$mcp;dashboard_port=$dashboard}
        [IO.File]::WriteAllText($cfg,($settings|ConvertTo-Json -Compress -Depth 4),$utf)
        $info=New-Object Diagnostics.ProcessStartInfo;$info.FileName=$exe;$info.Arguments='--serve --config "'+$cfg+'"';$info.WorkingDirectory=$root;$info.UseShellExecute=$false;$info.CreateNoWindow=$true;$info.RedirectStandardOutput=$true;$info.RedirectStandardError=$true
        $info.EnvironmentVariables['PATH']=$env:SystemRoot+'\System32';$info.EnvironmentVariables['PYTHONHOME']='';$info.EnvironmentVariables['PYTHONPATH']=''
        $proc=$null;$ready=$false
        try {
            $sw=[Diagnostics.Stopwatch]::StartNew();$proc=[Diagnostics.Process]::Start($info)
            while($sw.ElapsedMilliseconds -lt 6000) {
                if($proc.HasExited){throw ('EXE exited before ready: '+$proc.ExitCode)}
                $client=New-Object Net.Sockets.TcpClient
                try {
                    $ar=$client.BeginConnect('127.0.0.1',$mcp,$null,$null)
                    if(!$ar.AsyncWaitHandle.WaitOne(35)){continue};$client.EndConnect($ar)
                    $stream=$client.GetStream();$stream.ReadTimeout=1000;$bytes=[Text.Encoding]::ASCII.GetBytes("GET /healthz HTTP/1.1`r`nHost: 127.0.0.1:$mcp`r`nConnection: close`r`n`r`n");$stream.Write($bytes,0,$bytes.Length)
                    $reader=New-Object IO.StreamReader($stream);$msg=$reader.ReadToEnd()
                    if($msg.StartsWith('HTTP/1.1 200') -and $msg.Contains('"ok":true') -and !$proc.HasExited){$sw.Stop();$times+=,$sw.ElapsedMilliseconds;$ready=$true;break}
                } catch [Net.Sockets.SocketException] { } finally { $client.Dispose() }
                Start-Sleep -Milliseconds 5
            }
            if(!$ready){throw 'Local /healthz readiness timeout'}
        } finally { if($proc){if(!$proc.HasExited){$proc.Kill();[void]$proc.WaitForExit(3000)};$proc.Dispose()} }
    }
    $vals=@($times|Sort-Object);$idx=[int][Math]::Floor($vals.Count/2);$median=if($vals.Count%2){$vals[$idx]}else{($vals[$idx-1]+$vals[$idx])/2}
    [pscustomobject]@{samples_ms=$times;median_ms=$median;exe_bytes=(Get-Item -LiteralPath $exe).Length;sha256=(Get-FileHash -LiteralPath $exe -Algorithm SHA256).Hash.ToLowerInvariant();environment='isolated config, loopback, Windows System32 PATH; no CAD or tunnel';measure='process launch to HTTP 200'}
} finally { if([IO.Directory]::Exists($root)){[IO.Directory]::Delete($root,$true)} }
