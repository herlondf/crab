<#
  Gera em dist\ os arquivos do Windows, no molde do Spider:
    crab-windows-x86_64-setup.exe  instalador (Inno Setup): menu Iniciar, início com o Windows,
                                   firewall e o Crab aberto no fim
    crab-windows-x86_64.zip        crab.exe solto (para quem prefere `crab install`)

  Rode da raiz depois de `cargo build --release --locked`, ou deixe o script compilar.
  Confere que o crab.exe não precisa do runtime do Visual C++ (crt-static em .cargo/config.toml).
  Precisa do Inno Setup 6 (iscc): `choco install innosetup` ou `winget install JRSoftware.InnoSetup`;
  sem ele só sai o zip, a não ser com -Strict (CI).
#>
param([switch] $Strict)
$ErrorActionPreference = 'Stop'
Set-Location (Join-Path $PSScriptRoot '..')

$version = (Select-String -Path Cargo.toml -Pattern '^version = "(.*)"').Matches[0].Groups[1].Value
$exe = 'target\release\crab.exe'
if (-not (Test-Path $exe)) {
  cargo build --release --locked
  if ($LASTEXITCODE) { throw 'cargo build falhou' }
}
New-Item -ItemType Directory -Force dist | Out-Null

# Sem VCRUNTIME140.dll e afins: o exe precisa rodar num Windows limpo.
$vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
if (Test-Path $vswhere) {
  $vs = & $vswhere -latest -products * -property installationPath
  $dumpbin = Get-ChildItem "$vs\VC\Tools\MSVC\*\bin\Hostx64\x64\dumpbin.exe" -ErrorAction SilentlyContinue |
    Select-Object -First 1
}
if ($dumpbin) {
  $deps = & $dumpbin.FullName /dependents $exe | Out-String
  if ($deps -match '(?i)vcruntime|msvcp|api-ms-win-crt') {
    Write-Host $deps
    throw 'o crab.exe depende do runtime do Visual C++ (veja crt-static em .cargo/config.toml)'
  }
  Write-Host 'O crab.exe não precisa do runtime do Visual C++.'
} elseif ($Strict) {
  throw 'dumpbin não encontrado; não dá para conferir o runtime do C'
} else {
  Write-Warning 'dumpbin não encontrado; pulando a conferência do runtime do C'
}

$zip = 'dist\crab-windows-x86_64.zip'
Remove-Item $zip -ErrorAction SilentlyContinue
Compress-Archive -Path $exe, 'assets\crab.ico', README.md -DestinationPath $zip

$iscc = Get-Command iscc -ErrorAction SilentlyContinue
if (-not $iscc) {
  $guess = "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe"
  if (Test-Path $guess) { $iscc = Get-Item $guess }
}
if ($iscc) {
  $path = if ($iscc.Source) { $iscc.Source } else { $iscc.FullName }
  & $path /Q "/DAppVersion=$version" packaging\windows\crab.iss
  if ($LASTEXITCODE) { throw 'iscc falhou' }
} elseif ($Strict) {
  throw 'Inno Setup (iscc) não encontrado'
} else {
  Write-Warning 'Inno Setup (iscc) não encontrado; pulando o instalador'
}

Get-ChildItem dist
