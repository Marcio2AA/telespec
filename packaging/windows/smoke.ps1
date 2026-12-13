# Teste de fumaça no CI: instala em silêncio, abre o app tocando uma live, tira um print e falha
# se o app não abrir ou o vídeo não tocar. A máquina do CI não tem GPU nem OpenGL 3: para o teste
# entra o OpenGL por software do Mesa (llvmpipe) na pasta instalada; ele NÃO vai no pacote.
$ErrorActionPreference = "Stop"
$root = (Resolve-Path "$PSScriptRoot\..\..").Path
$build = "$root\build"
$setup = Get-ChildItem "$build\TeleSpec-*-instalador.exe" | Select-Object -First 1
$dest = "$build\instalado"
& $setup.FullName /VERYSILENT /SUPPRESSMSGBOXES /NORESTART "/DIR=$dest" /TASKS=desktopicon | Out-Null
Start-Sleep 2
$exe = "$dest\TeleSpec.exe"
if (-not (Test-Path $exe)) { throw "o instalador não instalou $exe" }
Get-ChildItem $dest | ForEach-Object { Write-Host "  $($_.Name)  $([math]::Round($_.Length / 1MB, 1)) MB" }
$lnk = Get-ChildItem "$env:APPDATA\Microsoft\Windows\Start Menu\Programs" -Filter "TeleSpec.lnk" -Recurse
Write-Host "atalho no Iniciar: $([bool]$lnk)"

$mesa = "$build\mesa"
New-Item -ItemType Directory -Force $mesa | Out-Null
gh release download -R pal1000/mesa-dist-win --pattern "mesa3d-*-release-msvc.7z" -D $mesa --clobber
if ($LASTEXITCODE) { throw "download do Mesa falhou" }
7z x (Get-ChildItem "$mesa\*.7z" | Select-Object -First 1).FullName "-o$mesa" -y | Out-Null
Copy-Item "$mesa\x64\opengl32.dll", "$mesa\x64\libgallium_wgl.dll" $dest
Get-ChildItem "$mesa\x64\libglapi.dll" -ErrorAction SilentlyContinue | Copy-Item -Destination $dest
$env:GALLIUM_DRIVER = "llvmpipe"

$ch = (python -I "$root\packaging\canal_teste.py" twitch | Out-String).Trim()
if (-not $ch) { $ch = "kick:" + (python -I "$root\packaging\canal_teste.py" kick | Out-String).Trim() }
Write-Host "canal de teste: $ch"

$log = "$build\windows-smoke.log"
$env:APPDATA = "$build\cfg"            # config de teste (não a do usuário)
$env:TELESPEC_LOG = $log
$env:TELESPEC_NO_UPDATE = "1"
$env:TELESPEC_PLAY = $ch
$env:TELESPEC_SHOT = "$build\windows-smoke.png"
$env:TELESPEC_SHOT_DELAY = "45000"
$p = Start-Process -FilePath $exe -PassThru -RedirectStandardError "$build\windows-smoke.err"
if (-not $p.WaitForExit(120000)) { $p.Kill(); Write-Host "o app não fechou sozinho" }
Write-Host "saída: $($p.ExitCode)"

if (Test-Path $log) {
    Select-String -Path $log -Pattern "vídeo|decodifica|OpenGL|erro|print" | Select-Object -First 50 | ForEach-Object { $_.Line }
} else { Get-Content "$build\windows-smoke.err" -ErrorAction SilentlyContinue; throw "sem log: o app não chegou a abrir" }
if (Select-String -Path $log, "$build\windows-smoke.err" -Pattern "panicked") { Get-Content "$build\windows-smoke.err"; throw "pânico no app" }
if (-not (Test-Path "$build\windows-smoke.png")) { Get-Content $log -Tail 60; throw "sem print: o app não chegou a abrir" }
if (-not (Select-String -Path $log -Pattern "vídeo [0-9]+p, decodificação")) { throw "o vídeo não chegou a tocar" }
Write-Host "OK"
