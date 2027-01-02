param(
    [string]$Version = "latest",
    [string]$InstallDir = (Join-Path $env:LOCALAPPDATA "Programs\OnethyCode"),
    [switch]$NoShortcuts,
    [switch]$NoLaunch
)

$ErrorActionPreference = "Stop"

$Repo = "danie2022157-ui/onethy-code-rust"
$ApiUrl = if ($Version -eq "latest") {
    "https://api.github.com/repos/$Repo/releases/latest"
} else {
    $tag = if ($Version.StartsWith("v")) { $Version } else { "v$Version" }
    "https://api.github.com/repos/$Repo/releases/tags/$tag"
}

Write-Host ""
Write-Host "Instalador OnethyCode" -ForegroundColor Cyan
Write-Host "Origem: $ApiUrl"
Write-Host "Destino: $InstallDir"
Write-Host ""

# 1. Consultar release no GitHub
$headers = @{ "User-Agent" = "OnethyCode-Installer" }
$release = Invoke-RestMethod -Uri $ApiUrl -Headers $headers -TimeoutSec 30
$tagName = $release.tag_name
Write-Host "[1/5] Release encontrada: $tagName" -ForegroundColor Green

$desktopAsset = $release.assets | Where-Object { $_.name -in @("OnethyCode.exe", "onethy-desktop.exe") } | Select-Object -First 1
$webviewAsset = $release.assets | Where-Object { $_.name -eq "WebView2Loader.dll" } | Select-Object -First 1
$cliAsset = $release.assets | Where-Object { $_.name -eq "onethy.exe" } | Select-Object -First 1
$uiAsset = $release.assets | Where-Object { $_.name -eq "web-ui.zip" } | Select-Object -First 1
$browserAsset = $release.assets | Where-Object { $_.name -eq "browser-engine-windows-x86_64.zip" } | Select-Object -First 1
$sumAsset = $release.assets | Where-Object { $_.name -in @("SHA256SUMS.txt", "checksums.txt") } | Select-Object -First 1

if (-not $desktopAsset -and -not $cliAsset) {
    throw "Nenhum executavel Windows encontrado na release $tagName."
}

# 2. Encerrar instancias abertas para permitir substituicao dos binarios
Write-Host "[2/5] Verificando instancias em execucao..." -ForegroundColor Cyan
foreach ($name in @("OnethyCode", "onethy")) {
    Get-Process -Name $name -ErrorAction SilentlyContinue | ForEach-Object {
        Write-Host "  Encerrando $($_.ProcessName) (PID $($_.Id))..." -ForegroundColor DarkYellow
        Stop-Process -Id $_.Id -Force -ErrorAction SilentlyContinue
    }
}
Start-Sleep -Milliseconds 400

# 3. Baixar, validar SHA-256 e instalar arquivos (com backup/rollback)
New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
$tmpDir = Join-Path ([System.IO.Path]::GetTempPath()) ("onethy-install-" + [Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Force -Path $tmpDir | Out-Null

$expectedHashes = @{}
if ($sumAsset) {
    try {
        $sumFile = Join-Path $tmpDir "SHA256SUMS.txt"
        Invoke-WebRequest -Uri $sumAsset.browser_download_url -Headers $headers -OutFile $sumFile -UseBasicParsing
        foreach ($line in (Get-Content -LiteralPath $sumFile)) {
            if ($line -match '^\s*([0-9a-fA-F]{64})\s+\*?(\S+)\s*$') {
                $expectedHashes[$Matches[2].ToLowerInvariant()] = $Matches[1].ToLowerInvariant()
            }
        }
    } catch {
        Write-Host "  Aviso: nao foi possivel baixar SHA256SUMS.txt; seguindo sem verificacao." -ForegroundColor DarkYellow
    }
}

function Verify-DownloadHash([string]$filePath, [string]$assetName) {
    $key = $assetName.ToLowerInvariant()
    if ($expectedHashes.ContainsKey($key)) {
        $actual = (Get-FileHash -LiteralPath $filePath -Algorithm SHA256).Hash.ToLowerInvariant()
        if ($actual -ne $expectedHashes[$key]) {
            throw "Falha de integridade SHA-256 para $assetName (esperado $($expectedHashes[$key]), obtido $actual)."
        }
        Write-Host "  SHA-256 verificado: $assetName" -ForegroundColor DarkGreen
    }
}

$backups = @()
try {
    Write-Host "[3/5] Baixando arquivos da release $tagName..." -ForegroundColor Cyan
    if ($desktopAsset) {
        $dstDesktop = Join-Path $tmpDir "OnethyCode.exe"
        Invoke-WebRequest -Uri $desktopAsset.browser_download_url -Headers $headers -OutFile $dstDesktop -UseBasicParsing
        Verify-DownloadHash $dstDesktop $desktopAsset.name
        $targetDesktop = Join-Path $InstallDir "OnethyCode.exe"
        if (Test-Path -LiteralPath $targetDesktop) {
            Copy-Item -LiteralPath $targetDesktop -Destination "$targetDesktop.bak" -Force
            $backups += @{ dst = $targetDesktop; bak = "$targetDesktop.bak" }
        }
        Copy-Item -LiteralPath $dstDesktop -Destination $targetDesktop -Force
        Write-Host "  Instalado: OnethyCode.exe" -ForegroundColor Green
    }
    if ($webviewAsset) {
        $dstDll = Join-Path $tmpDir "WebView2Loader.dll"
        Invoke-WebRequest -Uri $webviewAsset.browser_download_url -Headers $headers -OutFile $dstDll -UseBasicParsing
        Verify-DownloadHash $dstDll $webviewAsset.name
        $targetDll = Join-Path $InstallDir "WebView2Loader.dll"
        if (Test-Path -LiteralPath $targetDll) {
            Copy-Item -LiteralPath $targetDll -Destination "$targetDll.bak" -Force
            $backups += @{ dst = $targetDll; bak = "$targetDll.bak" }
        }
        Copy-Item -LiteralPath $dstDll -Destination $targetDll -Force
        Write-Host "  Instalado: WebView2Loader.dll" -ForegroundColor Green
    }
    if ($cliAsset) {
        $dstCli = Join-Path $tmpDir "onethy.exe"
        Invoke-WebRequest -Uri $cliAsset.browser_download_url -Headers $headers -OutFile $dstCli -UseBasicParsing
        Verify-DownloadHash $dstCli $cliAsset.name
        $targetCli = Join-Path $InstallDir "onethy.exe"
        if (Test-Path -LiteralPath $targetCli) {
            Copy-Item -LiteralPath $targetCli -Destination "$targetCli.bak" -Force
            $backups += @{ dst = $targetCli; bak = "$targetCli.bak" }
        }
        Copy-Item -LiteralPath $dstCli -Destination $targetCli -Force
        Write-Host "  Instalado: onethy.exe" -ForegroundColor Green
    }
    if ($uiAsset) {
        $dstZip = Join-Path $tmpDir "web-ui.zip"
        $extractDir = Join-Path $tmpDir "web-ui-extract"
        Invoke-WebRequest -Uri $uiAsset.browser_download_url -Headers $headers -OutFile $dstZip -UseBasicParsing
        Verify-DownloadHash $dstZip $uiAsset.name
        Expand-Archive -LiteralPath $dstZip -DestinationPath $extractDir -Force
        $targetUi = Join-Path $InstallDir "web-ui"
        if (Test-Path $targetUi) {
            Remove-Item -LiteralPath $targetUi -Recurse -Force
        }
        $nested = Join-Path $extractDir "web-ui"
        if (Test-Path $nested) {
            Move-Item -LiteralPath $nested -Destination $targetUi
        } else {
            Move-Item -LiteralPath $extractDir -Destination $targetUi
        }
        Write-Host "  Instalado: web-ui\" -ForegroundColor Green
    }
    $browserUrl = if ($browserAsset) { $browserAsset.browser_download_url } else { $null }
    $browserHash = $null
    if (-not $browserUrl) {
        try {
            $bManifest = Invoke-RestMethod -Uri "https://raw.githubusercontent.com/$Repo/main/browser-engine/manifest.json" -Headers $headers -TimeoutSec 20
            $winArt = $bManifest.artifacts | Where-Object { $_.os -eq "windows" -and $_.arch -eq "x86_64" } | Select-Object -First 1
            if ($winArt) {
                $browserUrl = $winArt.url
                $browserHash = $winArt.sha256.ToLowerInvariant()
            }
        } catch {}
    }
    if ($browserUrl) {
        $dstBrowserZip = Join-Path $tmpDir "browser-engine-windows-x86_64.zip"
        $extractBrowser = Join-Path $tmpDir "browser-engine-extract"
        Write-Host "  Baixando motor do navegador nativo (CEF)..." -ForegroundColor Cyan
        Invoke-WebRequest -Uri $browserUrl -Headers $headers -OutFile $dstBrowserZip -UseBasicParsing
        if ($browserAsset) {
            Verify-DownloadHash $dstBrowserZip $browserAsset.name
        } elseif ($browserHash) {
            $actualB = (Get-FileHash -LiteralPath $dstBrowserZip -Algorithm SHA256).Hash.ToLowerInvariant()
            if ($actualB -ne $browserHash) { throw "Falha de integridade SHA-256 para motor CEF." }
            Write-Host "  SHA-256 verificado: browser-engine-windows-x86_64.zip" -ForegroundColor DarkGreen
        }
        Expand-Archive -LiteralPath $dstBrowserZip -DestinationPath $extractBrowser -Force
        $targetBrowser = Join-Path $InstallDir "browser-engine\158.0.7"
        if (Test-Path $targetBrowser) {
            Remove-Item -LiteralPath $targetBrowser -Recurse -Force
        }
        New-Item -ItemType Directory -Force -Path (Split-Path -Parent $targetBrowser) | Out-Null
        Move-Item -LiteralPath $extractBrowser -Destination $targetBrowser
        Write-Host "  Instalado: browser-engine\158.0.7\" -ForegroundColor Green
    }
    foreach ($b in $backups) {
        if (Test-Path -LiteralPath $b.bak) { Remove-Item -LiteralPath $b.bak -Force -ErrorAction SilentlyContinue }
    }
} catch {
    foreach ($b in $backups) {
        if (Test-Path -LiteralPath $b.bak) { Copy-Item -LiteralPath $b.bak -Destination $b.dst -Force -ErrorAction SilentlyContinue }
    }
    throw
} finally {
    if (Test-Path $tmpDir) {
        Remove-Item -LiteralPath $tmpDir -Recurse -Force -ErrorAction SilentlyContinue
    }
}

# 4. Adicionar ao PATH do usuario
Write-Host "[4/5] Configurando PATH do usuario..." -ForegroundColor Cyan
$userPath = [Environment]::GetEnvironmentVariable("Path", "User")
$segments = @()
if ($userPath) {
    $segments = $userPath.Split(";") | Where-Object { $_ -and $_.Trim() -ne "" }
}
if ($segments -notcontains $InstallDir) {
    $newPath = (@($segments) + $InstallDir) -join ";"
    [Environment]::SetEnvironmentVariable("Path", $newPath, "User")
    Write-Host "  Adicionado ao PATH do usuario: $InstallDir" -ForegroundColor Green
} else {
    Write-Host "  PATH do usuario ja contem: $InstallDir" -ForegroundColor DarkGray
}

# 5. Criar atalhos no Menu Iniciar e Area de Trabalho
if (-not $NoShortcuts -and (Test-Path (Join-Path $InstallDir "OnethyCode.exe"))) {
    Write-Host "[5/5] Criando atalhos..." -ForegroundColor Cyan
    $shell = New-Object -ComObject WScript.Shell
    $exePath = Join-Path $InstallDir "OnethyCode.exe"
    $locations = @(
        (Join-Path ([Environment]::GetFolderPath("Desktop")) "OnethyCode.lnk"),
        (Join-Path ([Environment]::GetFolderPath("Programs")) "OnethyCode.lnk")
    )
    foreach ($lnkPath in $locations) {
        $shortcut = $shell.CreateShortcut($lnkPath)
        $shortcut.TargetPath = $exePath
        $shortcut.WorkingDirectory = $env:USERPROFILE
        $shortcut.Description = "OnethyCode"
        $shortcut.IconLocation = "$exePath,0"
        $shortcut.Save()
        Write-Host "  Atalho criado: $lnkPath" -ForegroundColor Green
    }
}

Write-Host ""
Write-Host "Instalacao concluida com sucesso ($tagName)!" -ForegroundColor Green
Write-Host "Reinicie o terminal para usar o comando 'onethy' de qualquer pasta."
Write-Host ""

if (-not $NoLaunch -and (Test-Path (Join-Path $InstallDir "OnethyCode.exe"))) {
    Start-Process -FilePath (Join-Path $InstallDir "OnethyCode.exe") | Out-Null
}
