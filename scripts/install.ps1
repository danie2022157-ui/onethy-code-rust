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
Write-Host "Instalador OnethyCode (100% Rust)" -ForegroundColor Cyan
Write-Host "Origem: $ApiUrl"
Write-Host "Destino: $InstallDir"
Write-Host ""

# 1. Consultar release no GitHub
$headers = @{ "User-Agent" = "OnethyCode-Installer" }
$release = Invoke-RestMethod -Uri $ApiUrl -Headers $headers -TimeoutSec 30
$tagName = $release.tag_name
Write-Host "[1/5] Release encontrada: $tagName" -ForegroundColor Green

$desktopAsset = $release.assets | Where-Object { $_.name -in @("OnethyCode.exe", "onethy-desktop.exe") } | Select-Object -First 1
$cliAsset = $release.assets | Where-Object { $_.name -eq "onethy.exe" } | Select-Object -First 1
$uiAsset = $release.assets | Where-Object { $_.name -eq "web-ui.zip" } | Select-Object -First 1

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

# 3. Baixar e instalar arquivos
New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
$tmpDir = Join-Path ([System.IO.Path]::GetTempPath()) ("onethy-install-" + [Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Force -Path $tmpDir | Out-Null

try {
    Write-Host "[3/5] Baixando arquivos da release $tagName..." -ForegroundColor Cyan
    if ($desktopAsset) {
        $dstDesktop = Join-Path $tmpDir "OnethyCode.exe"
        Invoke-WebRequest -Uri $desktopAsset.browser_download_url -Headers $headers -OutFile $dstDesktop -UseBasicParsing
        Copy-Item -LiteralPath $dstDesktop -Destination (Join-Path $InstallDir "OnethyCode.exe") -Force
        Write-Host "  Instalado: OnethyCode.exe" -ForegroundColor Green
    }
    if ($cliAsset) {
        $dstCli = Join-Path $tmpDir "onethy.exe"
        Invoke-WebRequest -Uri $cliAsset.browser_download_url -Headers $headers -OutFile $dstCli -UseBasicParsing
        Copy-Item -LiteralPath $dstCli -Destination (Join-Path $InstallDir "onethy.exe") -Force
        Write-Host "  Instalado: onethy.exe" -ForegroundColor Green
    }
    if ($uiAsset) {
        $dstZip = Join-Path $tmpDir "web-ui.zip"
        $extractDir = Join-Path $tmpDir "web-ui-extract"
        Invoke-WebRequest -Uri $uiAsset.browser_download_url -Headers $headers -OutFile $dstZip -UseBasicParsing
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
        $shortcut.WorkingDirectory = $InstallDir
        $shortcut.Description = "OnethyCode (100% Rust)"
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
