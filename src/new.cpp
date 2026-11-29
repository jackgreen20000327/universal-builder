#include <Windows.h>
#include <string>
#include <vector>
#include <exception>

#pragma comment(lib, "Advapi32.lib")

// ============================================================
// Windows 错误码转换
// ============================================================

static std::wstring GetWin32ErrorText(DWORD errorCode)
{
    LPWSTR buffer = nullptr;

    DWORD length = FormatMessageW(
        FORMAT_MESSAGE_ALLOCATE_BUFFER |
        FORMAT_MESSAGE_FROM_SYSTEM |
        FORMAT_MESSAGE_IGNORE_INSERTS,
        nullptr,
        errorCode,
        0,
        reinterpret_cast<LPWSTR>(&buffer),
        0,
        nullptr
    );

    std::wstring result;

    if (length && buffer)
    {
        result.assign(buffer, length);
    }
    else
    {
        result = L"无法获取系统错误描述";
    }

    if (buffer)
    {
        LocalFree(buffer);
    }

    while (!result.empty() &&
           (result.back() == L'\r' ||
            result.back() == L'\n'))
    {
        result.pop_back();
    }

    return result;
}

// ============================================================
// 统一错误日志
// ============================================================

static void LogWin32Error(
    const wchar_t* operation,
    DWORD errorCode)
{
    const std::wstring message =
        GetWin32ErrorText(errorCode);

    Log(
        L"ERROR",
        L"%ls 失败: Code=%lu (0x%08lX), Message=%ls",
        operation,
        errorCode,
        errorCode,
        message.c_str()
    );
}

// ============================================================
// 资源提取及诊断
// ============================================================

static bool ExtractResourceTo(
    const std::wstring& outPath,
    int resId,
    WORD expectMachine)
{
    Log(L"DEBUG", L"[部署] 开始资源检查");

    Log(
        L"DEBUG",
        L"[部署] ID=%d, Path=%ls, Machine=0x%04X",
        resId,
        outPath.c_str(),
        static_cast<unsigned int>(expectMachine)
    );

    // 1. 参数检查

    if (outPath.empty())
    {
        Log(L"ERROR", L"[部署] 输出路径为空");
        return false;
    }

    if (resId <= 0 || resId > 65535)
    {
        Log(L"ERROR", L"[部署] 资源 ID 无效: %d", resId);
        return false;
    }

    // 2. 获取资源所在模块

    HMODULE hModule = GetModuleHandleW(nullptr);

    if (!hModule)
    {
        LogWin32Error(
            L"[部署] GetModuleHandleW",
            GetLastError()
        );
        return false;
    }

    Log(L"DEBUG", L"[部署] 当前 EXE 模块获取成功");

    // 3. 查找资源

    HRSRC hRes = FindResourceW(
        hModule,
        MAKEINTRESOURCEW(resId),
        RT_RCDATA
    );

    if (!hRes)
    {
        LogWin32Error(
            L"[部署] FindResourceW",
            GetLastError()
        );
        return false;
    }

    Log(L"DEBUG", L"[部署] FindResourceW 成功");

    // 4. 获取资源大小

    DWORD size = SizeofResource(hModule, hRes);

    if (size == 0)
    {
        LogWin32Error(
            L"[部署] SizeofResource",
            GetLastError()
        );
        return false;
    }

    Log(
        L"DEBUG",
        L"[部署] 资源大小: %lu 字节",
        size
    );

    // 5. 加载资源

    HGLOBAL hGlob = LoadResource(hModule, hRes);

    if (!hGlob)
    {
        LogWin32Error(
            L"[部署] LoadResource",
            GetLastError()
        );
        return false;
    }

    Log(L"DEBUG", L"[部署] LoadResource 成功");

    BYTE* pData =
        static_cast<BYTE*>(LockResource(hGlob));

    if (!pData)
    {
        Log(L"ERROR", L"[部署] LockResource 返回空指针");
        return false;
    }

    Log(L"DEBUG", L"[部署] LockResource 成功");

    // 6. PE 校验

    std::wstring errMsg;

    Log(L"DEBUG", L"[部署] 开始 PE 校验");

    if (!IsValidPeDll(
            pData,
            size,
            expectMachine,
            errMsg))
    {
        Log(
            L"ERROR",
            L"[部署] PE 校验失败: ID=%d, 原因=%ls",
            resId,
            errMsg.c_str()
        );

        return false;
    }

    Log(L"DEBUG", L"[部署] PE 校验通过");

    // 7. 打开输出文件

    Log(
        L"DEBUG",
        L"[部署] 准备打开输出文件: %ls",
        outPath.c_str()
    );

    HANDLE hFile = CreateFileW(
        outPath.c_str(),
        GENERIC_WRITE,
        0,
        nullptr,
        CREATE_ALWAYS,
        FILE_ATTRIBUTE_NORMAL,
        nullptr
    );

    if (hFile == INVALID_HANDLE_VALUE)
    {
        LogWin32Error(
            L"[部署] CreateFileW",
            GetLastError()
        );

        return false;
    }

    // 8. 写入资源

    DWORD written = 0;

    BOOL ok = WriteFile(
        hFile,
        pData,
        size,
        &written,
        nullptr
    );

    // 必须在 CloseHandle 之前保存错误码

    DWORD writeError =
        ok ? ERROR_SUCCESS : GetLastError();

    BOOL closeOk = CloseHandle(hFile);

    DWORD closeError =
        closeOk ? ERROR_SUCCESS : GetLastError();

    if (!ok)
    {
        LogWin32Error(
            L"[部署] WriteFile",
            writeError
        );

        return false;
    }

    if (written != size)
    {
        Log(
            L"ERROR",
            L"[部署] 写入不完整: 期望=%lu, 实际=%lu",
            size,
            written
        );

        return false;
    }

    if (!closeOk)
    {
        LogWin32Error(
            L"[部署] CloseHandle",
            closeError
        );

        return false;
    }

    Log(
        L"INFO",
        L"[部署] 资源写入成功: %ls (%lu 字节)",
        outPath.c_str(),
        written
    );

    return true;
}

// ============================================================
// 安全读取 Windows ProductName
// ============================================================

static std::wstring ReadProductNameFromRegistry()
{
    constexpr wchar_t subKey[] =
        L"SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion";

    constexpr wchar_t valueName[] =
        L"ProductName";

    constexpr DWORD flags =
        RRF_RT_REG_SZ |
        RRF_SUBKEY_WOW6464KEY;

    constexpr DWORD maxBytes = 64 * 1024;

    Log(L"DEBUG", L"[注册表] 开始读取 ProductName");

    Log(
        L"DEBUG",
        L"[注册表] 路径: HKLM\\%ls",
        subKey
    );

    try
    {
        // 最多尝试三次，处理查询期间数据长度变化

        for (int attempt = 1; attempt <= 3; ++attempt)
        {
            DWORD type = 0;
            DWORD cb = 0;

            Log(
                L"DEBUG",
                L"[注册表] 第 %d 次读取尝试",
                attempt
            );

            // 1. 查询缓冲区大小

            LSTATUS status = RegGetValueW(
                HKEY_LOCAL_MACHINE,
                subKey,
                valueName,
                flags,
                &type,
                nullptr,
                &cb
            );

            if (status != ERROR_SUCCESS)
            {
                LogWin32Error(
                    L"[注册表] 查询数据大小",
                    static_cast<DWORD>(status)
                );

                return L"";
            }

            Log(
                L"DEBUG",
                L"[注册表] Type=%lu, Size=%lu",
                type,
                cb
            );

            // 2. 检查数据类型

            if (type != REG_SZ)
            {
                Log(
                    L"ERROR",
                    L"[注册表] 数据类型不正确: %lu",
                    type
                );

                return L"";
            }

            // 3. 检查缓冲区大小

            if (cb < sizeof(wchar_t) ||
                cb > maxBytes ||
                cb % sizeof(wchar_t) != 0)
            {
                Log(
                    L"ERROR",
                    L"[注册表] 数据大小异常: %lu",
                    cb
                );

                return L"";
            }

            // 4. 动态分配缓冲区

            std::vector<wchar_t> buffer(
                cb / sizeof(wchar_t) + 1,
                L'\0'
            );

            DWORD capacity = static_cast<DWORD>(
                buffer.size() * sizeof(wchar_t)
            );

            // 5. 读取实际数据

            status = RegGetValueW(
                HKEY_LOCAL_MACHINE,
                subKey,
                valueName,
                flags,
                &type,
                buffer.data(),
                &capacity
            );

            if (status == ERROR_MORE_DATA)
            {
                Log(
                    L"WARN",
                    L"[注册表] 数据大小发生变化，重新查询"
                );

                continue;
            }

            if (status != ERROR_SUCCESS)
            {
                LogWin32Error(
                    L"[注册表] RegGetValueW",
                    static_cast<DWORD>(status)
                );

                return L"";
            }

            // 6. 确保字符串正确结束

            buffer.back() = L'\0';

            std::wstring result(buffer.data());

            if (result.empty())
            {
                Log(
                    L"WARN",
                    L"[注册表] ProductName 为空"
                );

                return L"";
            }

            Log(
                L"INFO",
                L"[注册表] ProductName=%ls",
                result.c_str()
            );

            return result;
        }

        Log(
            L"ERROR",
            L"[注册表] 超过最大重试次数"
        );
    }
    catch (const std::exception&)
    {
        Log(
            L"ERROR",
            L"[注册表] 发生 C++ 标准异常"
        );
    }
    catch (...)
    {
        Log(
            L"ERROR",
            L"[注册表] 发生未知 C++ 异常"
        );
    }

    return L"";
}