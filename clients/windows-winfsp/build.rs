fn main() {
    // WinFsp 的 DLL 不在系统 PATH 中：使用 MSVC delay-load，运行时由 winfsp_wrs::init() 按注册表路径加载。
    winfsp_wrs_build::build();
}
