param(
    [string]$Mode = "dev",
    [int]$Port = 4097
)

$ErrorActionPreference = "Stop"

$RepoRoot = "C:\Users\Danyel Ashford\Documents\OnethyCode-Rust"
$UiRoot = Join-Path $RepoRoot "ui"
$UiAppDir = Join-Path $UiRoot "packages\app"
$UiDistDir = Join-Path $UiAppDir "dist"
$InstallDir = Join-Path $env:LOCALAPPDATA "Programs\OnethyCode"
$DebugExe = Join-Path $RepoRoot "target\debug\onethy.exe"

function Setup-Env {
    $cargoBin = Join-Path $env:USERPROFILE ".cargo\bin"
    if ((Test-Path $cargoBin) -and ($env:PATH -notlike "*$cargoBin*")) {
        $env:PATH = "$cargoBin;$env:PATH"
    }
    $mingwPkg = Get-ChildItem (Join-Path $env:LOCALAPPDATA "Microsoft\WinGet\Packages") -Directory -Filter "BrechtSanders.WinLibs*" -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($mingwPkg) {
        $mingwBin = Join-Path $mingwPkg.FullName "mingw64\bin"
        if ((Test-Path $mingwBin) -and ($env:PATH -notlike "*$mingwBin*")) {
            $env:PATH = "$mingwBin;$env:PATH"
        }
    }
    if (-not $env:ONETHY_WEB_UI_DIR) {
        $repoWebUi = Join-Path $RepoRoot "web-ui"
        if (Test-Path (Join-Path $repoWebUi "index.html")) {
            $env:ONETHY_WEB_UI_DIR = $repoWebUi
        } else {
            $env:ONETHY_WEB_UI_DIR = Join-Path $InstallDir "web-ui"
        }
    }
    if (-not $env:ONETHY_MODELS_CATALOG) {
        $env:ONETHY_MODELS_CATALOG = Join-Path $InstallDir "models-catalog.json"
    }
    if (-not $env:ONETHY_DATA_DIR) {
        $env:ONETHY_DATA_DIR = Join-Path $env:LOCALAPPDATA "onethycode-dev"
    }
}

function Stop-PreviousWatchers {
    $others = Get-CimInstance Win32_Process -Filter "Name='powershell.exe' OR Name='pwsh.exe'" -ErrorAction SilentlyContinue |
        Where-Object {
            $_.ProcessId -ne $PID -and
            $_.CommandLine -match 'onethydev\.ps1'
        }
    foreach ($w in $others) {
        Write-Host "[onethydev] Encerrando watcher anterior (PID $($w.ProcessId))..." -ForegroundColor DarkYellow
        Stop-Process -Id $w.ProcessId -Force -ErrorAction SilentlyContinue
        Start-Sleep -Milliseconds 150
    }
}

function Stop-OnethyPortOwner([int]$TargetPort) {
    Stop-PreviousWatchers
    $pids = Get-NetTCPConnection -LocalPort $TargetPort -State Listen -ErrorAction SilentlyContinue |
        Select-Object -ExpandProperty OwningProcess -Unique
    foreach ($pidVal in $pids) {
        $proc = Get-Process -Id $pidVal -ErrorAction SilentlyContinue
        if ($proc -and $proc.ProcessName -match "^(OnethyCode|onethy)(\.old\.\d+)?$") {
            Write-Host "[onethydev] Encerrando instancia anterior ($($proc.ProcessName), PID $pidVal) na porta $TargetPort..." -ForegroundColor DarkYellow
            Stop-Process -Id $pidVal -Force -ErrorAction SilentlyContinue
            try { $null = $proc.WaitForExit(3000) } catch {}
        }
    }
    $devProcs = Get-Process -ErrorAction SilentlyContinue |
        Where-Object {
            $_.ProcessName -match "^onethy(\.old\.\d+)?$" -and
            $_.Path -and $_.Path -like "$RepoRoot\target\debug\onethy*"
        }
    foreach ($proc in $devProcs) {
        Write-Host "[onethydev] Encerrando processo dev anterior (PID $($proc.Id)) para liberar lock do banco..." -ForegroundColor DarkYellow
        Stop-Process -Id $proc.Id -Force -ErrorAction SilentlyContinue
        try { $null = $proc.WaitForExit(3000) } catch {}
    }
    Start-Sleep -Milliseconds 250
}

function Build-DebugCli {
    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    Get-ChildItem (Join-Path $RepoRoot "target\debug") -Filter "onethy.old.*.exe" -ErrorAction SilentlyContinue |
        ForEach-Object { Remove-Item $_.FullName -Force -ErrorAction SilentlyContinue }
    if (Test-Path $DebugExe) {
        $bak = Join-Path $RepoRoot "target\debug\onethy.old.$(Get-Random).exe"
        try { Move-Item -Path $DebugExe -Destination $bak -Force -ErrorAction Stop } catch {}
    }
    Push-Location $RepoRoot
    try {
        & cargo build -p onethy-cli
        $code = $LASTEXITCODE
    } finally {
        Pop-Location
    }
    $sw.Stop()
    return @{
        Success = ($code -eq 0)
        Seconds = [Math]::Round($sw.Elapsed.TotalSeconds, 2)
    }
}

function Wait-ServerReady([int]$TargetPort, [System.Diagnostics.Process]$Process = $null) {
    $url = "http://127.0.0.1:$TargetPort/api/info"
    for ($i = 0; $i -lt 50; $i++) {
        if ($Process -and $Process.HasExited) {
            return $false
        }
        try {
            $info = Invoke-RestMethod -Uri $url -TimeoutSec 2
            if (-not $Process -or $info.pid -eq $Process.Id) {
                return $true
            }
        } catch {
            Start-Sleep -Milliseconds 150
        }
    }
    return $false
}

function Open-AppWindow([string]$Url) {
    $candidates = @(
        "${env:ProgramFiles(x86)}\Microsoft\Edge\Application\msedge.exe",
        "$env:ProgramFiles\Microsoft\Edge\Application\msedge.exe",
        "$env:ProgramFiles\Google\Chrome\Application\chrome.exe"
    )
    $browser = $candidates | Where-Object { Test-Path $_ } | Select-Object -First 1
    if ($browser) {
        Start-Process -FilePath $browser -ArgumentList "--app=$Url", "--window-size=1360,860" | Out-Null
    } else {
        Start-Process $Url | Out-Null
    }
}

function Get-CrateStamp {
    $files = Get-ChildItem (Join-Path $RepoRoot "crates") -Recurse -File -ErrorAction SilentlyContinue |
        Where-Object { $_.Extension -eq ".rs" -or $_.Extension -eq ".html" -or $_.Name -eq "Cargo.toml" }
    $maxTicks = 0L
    $count = 0
    foreach ($f in $files) {
        $count++
        $t = $f.LastWriteTimeUtc.Ticks
        if ($t -gt $maxTicks) { $maxTicks = $t }
    }
    return "$count`:$maxTicks"
}

function Show-Help {
    Write-Host ""
    Write-Host "onethydev - Modo desenvolvedor rapido do OnethyCode (100% Rust)" -ForegroundColor Cyan
    Write-Host ""
    Write-Host "Uso:"
    Write-Host "  onethydev              Compila em debug rapido (sem LTO), abre a janela e recarrega automaticamente ao salvar .rs/Cargo.toml"
    Write-Host "  onethydev tui          Compila incrementalmente e abre a TUI nativa em Rust"
    Write-Host "  onethydev desktop      Compila debug do app Desktop Tauri nativo (sem tocar producao)"
    Write-Host "  onethydev ui           Sobe o backend Rust + Vite HMR (<100ms) para editar a UI sem recompilar Rust"
    Write-Host "  onethydev logs         Acompanha os logs organizados em tempo real (onethycode-dev/logs/onethy.log)"
    Write-Host "  onethydev sync         Compila ui/packages/app e sincroniza dist -> OnethyCode-Rust/web-ui (sem arquivos .map)"
    Write-Host "  onethydev doctor       Executa build incremental + diagnostico do ambiente Rust"
    Write-Host "  onethydev help         Mostra esta ajuda"
    Write-Host ""
    Write-Host "Opcional: passe uma porta como 2o argumento (padrao: 4097), ex: onethydev dev 4098"
    Write-Host ""
}

Setup-Env
$normalized = $Mode.Trim().ToLowerInvariant()

switch ($normalized) {
    { $_ -in @("help", "-h", "--help", "/?") } {
        Show-Help
        exit 0
    }
    "sync" {
        if (-not (Test-Path $UiAppDir)) {
            throw "Diretorio UI nao encontrado em $UiAppDir"
        }
        if (-not (Test-Path (Join-Path $UiRoot "node_modules"))) {
            Write-Host "[onethydev] Instalando dependencias em $UiRoot ..." -ForegroundColor Cyan
            Push-Location $UiRoot
            try {
                & bun install
                if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
            } finally {
                Pop-Location
            }
        }
        Write-Host "[onethydev] Compilando UI em $UiAppDir ..." -ForegroundColor Cyan
        Push-Location $UiAppDir
        try {
            & bun run build
            if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
        } finally {
            Pop-Location
        }
        $webDst = Join-Path $RepoRoot "web-ui"
        Write-Host "[onethydev] Sincronizando $UiDistDir -> $webDst (dev repo)..." -ForegroundColor Cyan
        & robocopy $UiDistDir $webDst /MIR /XF *.map /NFL /NDL /NJH /NJS /NP
        if ($LASTEXITCODE -ge 8) { exit $LASTEXITCODE }
        Write-Host "[onethydev] web-ui dev atualizada com sucesso." -ForegroundColor Green
        exit 0
    }
    "doctor" {
        $build = Build-DebugCli
        if (-not $build.Success) { exit 1 }
        $liveUrl = $null
        foreach ($probePort in @($Port, 4096)) {
            try {
                $r = Invoke-WebRequest -Uri "http://127.0.0.1:$probePort/api/info" -UseBasicParsing -TimeoutSec 1
                if ($r.StatusCode -eq 200) {
                    $liveUrl = "http://127.0.0.1:$probePort"
                    break
                }
            } catch {}
        }
        if ($liveUrl) {
            $info = Invoke-RestMethod -Uri "$liveUrl/api/info" -TimeoutSec 2
            $tools = Invoke-RestMethod -Uri "$liveUrl/api/tools" -TimeoutSec 2
            $models = Invoke-RestMethod -Uri "$liveUrl/api/model" -TimeoutSec 2
            $agents = Invoke-RestMethod -Uri "$liveUrl/api/agent" -TimeoutSec 2
            [ordered]@{
                status = "ok"
                runtime = "rust"
                live_server = $liveUrl
                version = $info.version
                pid = $info.pid
                tools = @($tools).Count
                models_enabled = @($models.data).Count
                agents = @($agents.data).Count
            } | ConvertTo-Json -Depth 4
            exit 0
        }
        & $DebugExe doctor
        exit $LASTEXITCODE
    }
    "desktop" {
        $env:CARGO_TARGET_DIR = "C:\Users\Public\onethy-target-dev"
        $drive = @("O:", "R:", "T:", "X:", "Y:", "Z:") | Where-Object { -not (Test-Path "$_\\") } | Select-Object -First 1
        if (-not $drive) { throw "Nenhuma letra de unidade livre para subst" }
        subst $drive $RepoRoot
        if ($LASTEXITCODE -ne 0) { throw "subst falhou" }
        try {
            Write-Host "[onethydev] Compilando onethy-desktop em debug (isolado da producao)..." -ForegroundColor Cyan
            Push-Location "$drive\crates\onethy-desktop"
            try {
                & cargo build
                if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
            } finally {
                Pop-Location
            }
        } finally {
            subst $drive /D | Out-Null
        }
        $desktopExe = "C:\Users\Public\onethy-target-dev\debug\onethy-desktop.exe"
        Write-Host "[onethydev] Abrindo OnethyCode Desktop Dev..." -ForegroundColor Green
        Start-Process -FilePath $desktopExe | Out-Null
        exit 0
    }
    "logs" {
        if (-not (Test-Path $DebugExe)) {
            $build = Build-DebugCli
            if (-not $build.Success) { exit 1 }
        }
        & $DebugExe logs --follow --lines 120
        exit $LASTEXITCODE
    }
    "tui" {
        $build = Build-DebugCli
        if (-not $build.Success) { exit 1 }
        Write-Host "[onethydev] Build debug pronto em $($build.Seconds)s. Abrindo TUI..." -ForegroundColor Green
        & $DebugExe
        exit $LASTEXITCODE
    }
    "ui" {
        Stop-OnethyPortOwner $Port
        $build = Build-DebugCli
        if (-not $build.Success) { exit 1 }
        $launchCwd = (Get-Location).Path
        $srv = Start-Process -FilePath $DebugExe -ArgumentList "serve", "--port", "$Port" -WorkingDirectory $launchCwd -PassThru -NoNewWindow
        try {
            if (-not (Wait-ServerReady $Port)) {
                throw "Servidor Rust nao respondeu na porta $Port"
            }
            if (Test-Path $UiAppDir) {
                if (-not (Test-Path (Join-Path $UiRoot "node_modules"))) {
                    Write-Host "[onethydev] Instalando dependencias em $UiRoot ..." -ForegroundColor Cyan
                    Push-Location $UiRoot
                    try {
                        & bun install
                        if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
                    } finally {
                        Pop-Location
                    }
                }
                Write-Host "[onethydev] Backend Rust pronto em http://127.0.0.1:$Port | Subindo Vite HMR (ui/packages/app)..." -ForegroundColor Green
                $env:VITE_OPENCODE_SERVER_PORT = "$Port"
                Push-Location $UiAppDir
                try {
                    & bun run dev
                } finally {
                    Pop-Location
                }
            } else {
                Write-Host "[onethydev] Workspace ui/ nao encontrado; servindo OnethyCode-Rust/web-ui em http://127.0.0.1:$Port/" -ForegroundColor Yellow
                Open-AppWindow "http://127.0.0.1:$Port/"
                Wait-Process -Id $srv.Id
            }
        } finally {
            if ($srv -and -not $srv.HasExited) {
                Stop-Process -Id $srv.Id -Force -ErrorAction SilentlyContinue
            }
        }
        exit 0
    }
    "dev" {
        Stop-OnethyPortOwner $Port
        Write-Host "[onethydev] Compilando build debug incremental..." -ForegroundColor Cyan
        $build = Build-DebugCli
        if (-not $build.Success) { exit 1 }
        Write-Host "[onethydev] Compilado em $($build.Seconds)s." -ForegroundColor Green

        $launchCwd = (Get-Location).Path
        $srv = $null
        try {
            Stop-OnethyPortOwner $Port
            $srv = Start-Process -FilePath $DebugExe -ArgumentList "serve", "--port", "$Port" -WorkingDirectory $launchCwd -PassThru -NoNewWindow
            if (-not (Wait-ServerReady $Port $srv)) {
                throw "Servidor OnethyCode nao respondeu na porta $Port"
            }
            $appUrl = "http://127.0.0.1:$Port/"
            Write-Host "[onethydev] Ativo em $appUrl (workspace: $launchCwd)" -ForegroundColor Green
            Write-Host "[onethydev] Monitorando crates/*.rs e Cargo.toml para hot-reload automatico (Ctrl+C para sair)..." -ForegroundColor DarkCyan
            Open-AppWindow $appUrl

            $lastStamp = Get-CrateStamp
            while ($true) {
                Start-Sleep -Milliseconds 800
                $currentStamp = Get-CrateStamp
                if ($currentStamp -ne $lastStamp) {
                    $lastStamp = $currentStamp
                    Write-Host "[onethydev] Alteracao detectada. Recompilando..." -ForegroundColor Yellow
                    $rebuild = Build-DebugCli
                    if ($rebuild.Success) {
                        if ($srv -and -not $srv.HasExited) {
                            Stop-Process -Id $srv.Id -Force -ErrorAction SilentlyContinue
                            try { $null = $srv.WaitForExit(3000) } catch {}
                            Start-Sleep -Milliseconds 150
                        }
                        Stop-OnethyPortOwner $Port
                        $srv = Start-Process -FilePath $DebugExe -ArgumentList "serve", "--port", "$Port" -WorkingDirectory $launchCwd -PassThru -NoNewWindow
                        $null = Wait-ServerReady $Port $srv
                        Write-Host "[onethydev] Recarregado em $($rebuild.Seconds)s (http://127.0.0.1:$Port/)" -ForegroundColor Green
                    } else {
                        Write-Host "[onethydev] Erro de compilacao; mantendo servidor anterior ativo." -ForegroundColor Red
                    }
                }
            }
        } finally {
            if ($srv -and -not $srv.HasExited) {
                Stop-Process -Id $srv.Id -Force -ErrorAction SilentlyContinue
            }
        }
    }
    default {
        Write-Host "[onethydev] Modo desconhecido: $Mode" -ForegroundColor Red
        Show-Help
        exit 1
    }
}
