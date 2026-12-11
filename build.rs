use std::fs;
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/icon.ico");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR 未设置"));

    // rc.exe 以 .rc 所在目录为工作目录，图标与 .rc 放一起即可用相对路径引用。
    fs::copy(manifest_dir.join("assets/icon.ico"), out_dir.join("icon.ico"))
        .expect("复制 assets/icon.ico 失败");

    let version = env!("CARGO_PKG_VERSION");
    let mut numbers = version.split('.').map(|part| part.parse::<u16>().unwrap_or(0));
    let major = numbers.next().unwrap_or(0);
    let minor = numbers.next().unwrap_or(0);
    let patch = numbers.next().unwrap_or(0);

    // 资源 ID 1 的图标是 gpui 窗口图标与任务栏图标的来源（LoadImageW(module, 1)）。
    let rc = format!(
        r#"1 ICON "icon.ico"

1 VERSIONINFO
FILEVERSION {major},{minor},{patch},0
PRODUCTVERSION {major},{minor},{patch},0
FILEOS 0x00040004L
FILETYPE 0x00000001L
BEGIN
    BLOCK "StringFileInfo"
    BEGIN
        BLOCK "080404b0"
        BEGIN
            VALUE "FileDescription", "Mona"
            VALUE "FileVersion", "{version}"
            VALUE "InternalName", "mona"
            VALUE "OriginalFilename", "mona.exe"
            VALUE "ProductName", "Mona"
            VALUE "ProductVersion", "{version}"
        END
    END
    BLOCK "VarFileInfo"
    BEGIN
        VALUE "Translation", 0x0804, 1200
    END
END
"#
    );

    fs::write(out_dir.join("mona.rc"), rc).expect("写入 mona.rc 失败");

    embed_resource::compile(out_dir.join("mona.rc"), embed_resource::NONE)
        .manifest_required()
        .expect("嵌入 Windows 图标资源失败");
}
