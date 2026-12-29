@echo off
chcp 65001 >nul
setlocal EnableExtensions DisableDelayedExpansion

set "SCRIPT_DIR=%~dp0"
if "%SCRIPT_DIR:~-1%"=="\" set "SCRIPT_DIR=%SCRIPT_DIR:~0,-1%"
set "PACK_EXE=%SCRIPT_DIR%\leonidasub-pack.exe"

if not exist "%PACK_EXE%" (
    echo [ERROR] 缺少卸载程序，请将 leonidasub-pack.exe 与此脚本放在同一目录。
    echo Place leonidasub-pack.exe next to this script.
    pause
    exit /b 1
)

echo   LeonidaSub   卸载程序 / Uninstall
echo.
echo   [1] 仅卸载程序（保留 LeonidaSub.toml 配置与字幕库）
echo       Uninstall program only (keep LeonidaSub.toml and subtitle database)
echo   [2] 彻底卸载（同时删除配置、日志与字幕库，--purge）
echo       Uninstall program AND delete settings + subtitle database (--purge)
echo   [0] 取消 / Cancel
echo.

:prompt
set "CHOICE="
set /p "CHOICE=请选择 / Select [1/2/0]: "
if "%CHOICE%"=="0" (
    echo 已取消。 / Cancelled.
    exit /b 0
)
if "%CHOICE%"=="1" (
    set "EXTRA_ARGS="
    goto run_uninstall
)
if "%CHOICE%"=="2" (
    set "EXTRA_ARGS=--purge"
    goto run_uninstall
)
echo 无效输入，请输入 1、2 或 0。 / Invalid choice. Enter 1, 2, or 0.
goto prompt

:run_uninstall
"%PACK_EXE%" uninstall "%SCRIPT_DIR%" --yes %EXTRA_ARGS%
if errorlevel 1 (
    echo [ERROR] 卸载失败，请检查上方错误。 / Uninstall failed. Check the error above.
    pause
    exit /b 1
)

echo.
echo 卸载已完成。 / Uninstall complete.
pause
start "" /b cmd /c "ping -n 2 127.0.0.1 >nul & del /f /q "%PACK_EXE%" "%~f0" 2>nul"
exit /b 0
