# Monta o TeleSpec para Windows: TeleSpec.exe + libmpv-2.dll + yt-dlp.exe + bgutil (PO token do YouTube), instalador (Inno Setup)
# e zip portátil. Uso (Prompt do Visual Studio x64, com Rust e o gh logado): pwsh packaging/windows/build.ps1
$ErrorActionPreference = "Stop"
$root = (Resolve-Path "$PSScriptRoot\..\..").Path
Set-Location $root
$ver = (Select-String -Path Cargo.toml -Pattern '^version = "(.+)"').Matches[0].Groups[1].Value
$build = "$root\build"
New-Item -ItemType Directory -Force $build | Out-Null

# libmpv (builds do shinchiro, a referência para mpv no Windows; a versão sem "v3" roda em qualquer x64)
$mpvDir = "$build\mpv"
if (-not (Test-Path "$mpvDir\libmpv-2.dll")) {
    New-Item -ItemType Directory -Force $mpvDir | Out-Null
    gh release download -R shinchiro/mpv-winbuild-cmake --pattern "mpv-dev-x86_64-2*.7z" -D $mpvDir --clobber
    if ($LASTEXITCODE) { throw "download do libmpv falhou" }
    $7z = Get-ChildItem "$mpvDir\*.7z" | Select-Object -First 1
    Write-Host "libmpv: $($7z.Name)"
    7z x $7z.FullName "-o$mpvDir" -y | Out-Null
    if (-not (Test-Path "$mpvDir\libmpv-2.dll")) { throw "libmpv-2.dll não veio no pacote" }
}
# biblioteca de importação do MSVC (mpv.lib) gerada a partir das exportações da DLL
$names = dumpbin /exports "$mpvDir\libmpv-2.dll" | ForEach-Object {
    if ($_ -match '^\s+\d+\s+[0-9A-Fa-f]+\s+[0-9A-Fa-f]+\s+(mpv_\w+)') { $Matches[1] }
}
if ($names.Count -lt 20) { throw "poucas funções exportadas pela libmpv-2.dll ($($names.Count))" }
Set-Content -Encoding ascii "$mpvDir\mpv.def" (@("LIBRARY libmpv-2", "EXPORTS") + $names)
lib /nologo /def:"$mpvDir\mpv.def" /out:"$mpvDir\mpv.lib" /machine:x64
if ($LASTEXITCODE) { throw "lib.exe falhou" }
Write-Host "mpv.lib com $($names.Count) funções"

$env:TELESPEC_MPV_LIB_DIR = $mpvDir
cargo build --release --locked
if ($LASTEXITCODE) { throw "cargo build falhou" }

$app = "$build\dist\TeleSpec"
if (Test-Path $app) { Remove-Item -Recurse -Force $app }
New-Item -ItemType Directory -Force $app | Out-Null
Copy-Item "$root\target\release\telespec.exe" "$app\TeleSpec.exe"
Copy-Item "$mpvDir\libmpv-2.dll" $app
Invoke-WebRequest -Uri "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp.exe" -OutFile "$app\yt-dlp.exe"
& "$app\yt-dlp.exe" --version

# bgutil (PO token do YouTube: AV1 acima de 1080p): plugin do yt-dlp + servidor + deno, em bgutil\
# (o servidor é só JavaScript/WASM, sem o módulo nativo canvas)
$bgVer = "2.0.2"
$bgSha = "1f2ae9ec39405b8e80397dfc2551f58deed09d8dff4b2b8fbc314df8e091c0a1"
$bg = "$app\bgutil"
$tmp = "$build\bgutil-tmp"
if (Test-Path $tmp) { Remove-Item -Recurse -Force $tmp }
New-Item -ItemType Directory -Force $tmp, "$bg\plugins\bgutil", "$bg\server" | Out-Null
Invoke-WebRequest -Uri "https://github.com/Brainicism/bgutil-ytdlp-pot-provider/archive/$bgVer/bgutil-$bgVer.tar.gz" -OutFile "$tmp\bgutil.tar.gz"
if ((Get-FileHash "$tmp\bgutil.tar.gz" -Algorithm SHA256).Hash.ToLower() -ne $bgSha) { throw "SHA256 do bgutil não confere" }
New-Item -ItemType Directory -Force "$tmp\src" | Out-Null
tar -xzf "$tmp\bgutil.tar.gz" -C "$tmp\src" --strip-components=1
if ($LASTEXITCODE) { throw "não deu para extrair o bgutil" }
Invoke-WebRequest -Uri "https://github.com/denoland/deno/releases/latest/download/deno-x86_64-pc-windows-msvc.zip" -OutFile "$tmp\deno.zip"
Expand-Archive "$tmp\deno.zip" -DestinationPath $bg -Force
Copy-Item -Recurse "$tmp\src\plugin\yt_dlp_plugins" "$bg\plugins\bgutil\"
Copy-Item -Recurse "$tmp\src\server\src" "$bg\server\"
Copy-Item "$tmp\src\LICENSE" "$bg\LICENSE-bgutil"
$pkg = Get-Content "$tmp\src\server\package.json" -Raw | ConvertFrom-Json
$pkg.PSObject.Properties.Remove("devDependencies")
$pkg.dependencies.PSObject.Properties.Remove("canvas")
$pkg | ConvertTo-Json -Depth 10 | Set-Content -Encoding utf8NoBOM "$bg\server\package.json"
Set-Content -Encoding ascii "$bg\server\deno.json" "{}"
$env:DENO_DIR = "$tmp\deno-cache"
Push-Location "$bg\server"
& "$bg\deno.exe" install
if ($LASTEXITCODE) { throw "deno install do bgutil falhou" }
Pop-Location
Remove-Item -Recurse -Force $tmp
Write-Host "tamanho da pasta: $([math]::Round((Get-ChildItem $app -Recurse | Measure-Object Length -Sum).Sum / 1MB)) MB"

# zip portátil
$zip = "$build\TeleSpec-$ver-windows-x64-portatil.zip"
if (Test-Path $zip) { Remove-Item $zip }
Compress-Archive -Path $app -DestinationPath $zip -CompressionLevel Optimal

# instalador
$iscc = "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe"
if (-not (Test-Path $iscc)) { choco install innosetup -y --no-progress | Out-Null }
$env:TS_VERSION = $ver
& $iscc "$root\packaging\windows\installer.iss"
if ($LASTEXITCODE) { throw "Inno Setup falhou" }
Get-ChildItem "$build\TeleSpec-*" | ForEach-Object { Write-Host "$($_.Name)  $([math]::Round($_.Length / 1MB)) MB" }
