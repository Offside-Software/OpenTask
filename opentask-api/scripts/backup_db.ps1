# Manual database backup script for OpenTask (Windows PowerShell)
# Exports the `opentask` schema to `opentask-api/backup/opentask_backup_<timestamp>.sql`.

$ErrorActionPreference = "Stop"

$ScriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$ApiDir = Split-Path -Parent $ScriptDir
$RootDir = Split-Path -Parent $ApiDir
$BackupDir = if ($env:BACKUP_DIR) { $env:BACKUP_DIR } else { Join-Path $ApiDir "backup" }

# Locate pg_dump.exe
$PgDump = (Get-Command pg_dump.exe -ErrorAction SilentlyContinue).Source
if (-not $PgDump) {
    $Candidates = @(
        "D:\Installed Apps\PostgreSQL\18\bin\pg_dump.exe",
        "C:\Program Files\PostgreSQL\18\bin\pg_dump.exe",
        "C:\Program Files\PostgreSQL\17\bin\pg_dump.exe",
        "C:\Program Files\PostgreSQL\16\bin\pg_dump.exe"
    )
    foreach ($c in $Candidates) {
        if (Test-Path $c) { $PgDump = $c; break }
    }
}
if (-not $PgDump) {
    throw "pg_dump.exe not found. Add PostgreSQL bin directory to PATH."
}

# Parse .env if POSTGRESQL_DATABASE_URL is not already in environment
$DbUrl = $env:POSTGRESQL_DATABASE_URL
if (-not $DbUrl) {
    $EnvVars = @{}
    foreach ($envFile in @((Join-Path $RootDir ".env"), (Join-Path $ApiDir ".env"))) {
        if (Test-Path $envFile) {
            Get-Content $envFile | ForEach-Object {
                if ($_ -match '^\s*([A-Za-z_][A-Za-z0-9_]*)=(.*)$') {
                    $k = $Matches[1]
                    $v = $Matches[2].Trim().Trim('"').Trim("'")
                    $EnvVars[$k] = $v
                }
            }
        }
    }
    if ($EnvVars["POSTGRESQL_DATABASE_URL"]) {
        $DbUrl = $EnvVars["POSTGRESQL_DATABASE_URL"]
    } else {
        $u = if ($EnvVars["POSTGRESQL_USERNAME"]) { $EnvVars["POSTGRESQL_USERNAME"] } else { "postgres" }
        $p = $EnvVars["POSTGRESQL_PASSWORD"]
        $h = if ($EnvVars["POSTGRESQL_HOST"]) { $EnvVars["POSTGRESQL_HOST"] } else { "localhost" }
        $port = if ($EnvVars["POSTGRESQL_PORT"]) { $EnvVars["POSTGRESQL_PORT"] } else { "5432" }
        $db = if ($EnvVars["POSTGRESQL_DATABASE"]) { $EnvVars["POSTGRESQL_DATABASE"] } else { "postgres" }
        $DbUrl = if ($p) { "postgresql://${u}:${p}@${h}:${port}/${db}" } else { "postgresql://${u}@${h}:${port}/${db}" }
    }
}

New-Item -ItemType Directory -Path $BackupDir -Force | Out-Null
$Timestamp = (Get-Date).ToUniversalTime().ToString("yyyyMMdd_HHmmss")
$OutFile = Join-Path $BackupDir "opentask_backup_${Timestamp}.sql"
$TmpFile = "${OutFile}.tmp"

Write-Host "Backing up opentask schema to $OutFile ..."
& $PgDump $DbUrl --schema=opentask --no-owner --no-privileges --format=plain --file="$TmpFile"
if ($LASTEXITCODE -ne 0) {
    Remove-Item $TmpFile -ErrorAction SilentlyContinue
    throw "pg_dump exited with code $LASTEXITCODE"
}

Move-Item -Path $TmpFile -Destination $OutFile -Force
$Size = (Get-Item $OutFile).Length
Write-Host "Backup complete: $OutFile ($Size bytes)"
