@echo off
rem One-click build & package entry point for Windows.
rem All real work lives in scripts\build.ps1 so this file stays trivial.
setlocal
pushd "%~dp0"

powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0scripts\build.ps1" %*
set "RC=%ERRORLEVEL%"

popd
echo.
if not "%RC%"=="0" (
    echo [FAILED] exit code %RC%
    echo See the messages above for the reason and the fix.
) else (
    echo [OK] artifacts are in the dist folder.
)
echo.
pause
exit /b %RC%
