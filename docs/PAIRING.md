# PasteSpan 配对流程（3 步完成）

前提：relay 已按 [自部署指南](SELFHOST.md) 启动；各设备已安装 PasteSpan 客户端。首次配对只需要以下
3 步，每台设备只导入属于自己的配对文件，不要在多台设备间复制同一个 `device-<name>.toml`。

## 第 1 步：创建房间并生成配对

1. 在浏览器打开 `https://<你的中继域名>/admin`，输入 `PASTESPAN_ADMIN_TOKEN`。
2. 在“创建房间”中填写设备名（逗号分隔，例如 `mac,windows,android`），确认 Relay URL 为
   `wss://<你的中继域名>/v2/ws`，点击 **创建房间并生成配对**。
3. 页面会列出每台设备的二维码、配对链接和 `device-<name>.toml`。**请在离开页面前完成保存/导入**：
   明文设备令牌只在生成时显示一次，服务器只保存令牌哈希。

> 管理页还支持添加/移除设备、重新生成全部配对和删除房间；这些操作会轮换该房间所有设备的令牌，
> 旧配对会立即失效，需要所有设备重新导入新配置。

## 第 2 步：每台设备导入自己的配对配置

按下表选择对应平台的一种方式即可：

| 平台 | 导入方法 |
| --- | --- |
| **Android** | 用系统相机/二维码扫描器扫描该设备的二维码，系统会打开 `pastespan://pair?data=...`，PasteSpan 自动导入。也可复制“配对链接”粘贴到 App 的 **导入配对** 输入框，或直接粘贴 TOML。 |
| **Windows** | 方式一（文件）：下载 `device-windows.toml`，保存到数据目录为 `pairing.toml`：默认是 `pastespan.exe` 同级的 `PasteSpanData\pairing.toml`，若便携目录不可写则使用窗口底部显示的 `%LOCALAPPDATA%\PasteSpan\pairing.toml`，然后重启 PasteSpan。方式二（粘贴）：历史窗口点 **导入配对**，粘贴管理台复制的配对链接或 TOML 文本后点 **导入链接或 TOML**；导入后自动重连并刷新待确认对端。方式三（命令行）：`pastespan.exe --pair-link "<配对链接>"`（可选的手动 HKCU 协议注册见 Windows README，不会自动修改注册表）。 |
| **macOS** | 方式一（文件）：下载 `device-mac.toml`，保存为 `~/Library/Application Support/PasteSpan/pairing.toml`，然后重启 PasteSpan；也可用客户端 `--config <文件路径>` 直接指定。方式二（粘贴）：历史窗口点 **导入配对**，粘贴配对链接或 TOML 文本后导入。方式三（链接）：App 包已声明 `pastespan` URL scheme，可直接用系统打开 `pastespan://pair?data=...` 链接（或命令行 `--pair-link "<配对链接>"`），导入后自动重连并刷新待确认对端。 |

配对文件包含访问令牌，请勿发到聊天群、Issue 或上传公共网盘。设备名必须与第 1 步创建房间时的名字
对应（例如 Windows 用 `device-windows.toml`，macOS 用 `device-mac.toml`）。

桌面端说明：Windows/macOS 没有摄像头，不能直接扫屏幕上的二维码；可用手机相机或任意二维码扫描器扫描
**该桌面设备** 的二维码，再把得到的 `pastespan://pair?data=...` 链接通过本人设备间渠道发到电脑粘贴，
或直接在管理台点 **复制配对链接**。链接和 TOML 一样包含明文设备令牌，只在生成时显示一次；不要截图、
发群或上传公共网盘。桌面端导入同一房间（`room_id` 相同）的新链接/TOML 会保留已固定对端公钥，只有切换
到不同房间才清除；新对端仍需核对 16 位核对码并点击 **确认 `<peer>`**。链接导入不会跳过核对码、pin/`KeyMismatch`、
隐私排除或暂停同步等校验。

## 第 3 步：启动客户端，核对并确认对端

1. 启动各设备上的 PasteSpan（桌面端可从托盘/菜单栏图标打开历史窗口，Android 打开 App）。
2. 两台设备会显示相同的 **16 位核对码**（例如 `A1B2-C3D4-E5F6-7788`），请通过当面或可信渠道核对
   两端一致。
3. 在每台设备上点击对方的 **确认 `<peer>`**（例如 Android 确认 `mac`、`windows`，Mac 确认
   `android`、`windows`）。确认后对端公钥被固定，后续重连自动验证，无需重复确认。

确认前不会发送或接受剪贴板内容。若覆盖所有在线对端后仍显示 `KeyMismatch`，说明该对端身份公钥与
之前固定的不一致：确认是本人换机/重装后，点击该对端旁的 **解除旧公钥并重新配对 `<peer>`**
（macOS/Windows 在历史窗口，Android 在顶部操作条），客户端只删除本机保存的该对端旧固定公钥并
重新握手；不会删除本机设备身份、配对配置或其他对端的固定公钥。随后两端会显示新的 16 位核对码，
请重新核对并分别点击 **确认 `<peer>`**；确认前不会发送或接受剪贴板内容。无需手工删除 Keychain /
DPAPI 文件或卸载重装。不要直接关闭校验或分享私钥。

---

## 为什么客户端更新不会影响配对

正式更新按“同包名、同签名、原地覆盖安装”分发，配对文件和设备身份保存在独立持久化位置，不放在
程序二进制中：

| 平台 | 配对文件位置 | 设备身份与对端固定公钥 |
| --- | --- | --- |
| Android | 应用私有 `filesDir/pairing.toml`（升级覆盖安装保留） | `Android Keystore` 中 `pastespan_secrets_key` 加密保存，存于应用私有 SharedPreferences |
| Windows | 便携目录 `PasteSpanData\pairing.toml` 或 `%LOCALAPPDATA%\PasteSpan\pairing.toml` | 当前 Windows 用户的 DPAPI 加密文件 `identity.dpapi` / peer pin 映射 |
| macOS | `~/Library/Application Support/PasteSpan/pairing.toml` | 登录 Keychain 中服务 `io.github.zs1621.pastespan` 的 `identity` / peer pin 项 |

发布与升级必须遵守以下兼容约定：

1. **Android**：保持包名 `io.github.zs1621.pastespan`、相同发布签名密钥，`versionCode` 只递增；
   发布构建从固定 release keystore 签名（CI 使用 `ANDROID_RELEASE_KEYSTORE_BASE64`、
   `ANDROID_RELEASE_KEYSTORE_PASSWORD`、`ANDROID_RELEASE_KEY_ALIAS`、`ANDROID_RELEASE_KEY_PASSWORD`
   仓库 Secrets；缺少时构建直接失败），禁止再用每次新生成的 debug key 覆盖正式安装，也不能改变
   身份 KeyStore 别名或应用私有数据目录。升级用应用商店/系统安装器或 `adb install -r` 原地覆盖，
   不要先卸载。
2. **Windows**：只替换 `pastespan.exe`，保留同目录的 `PasteSpanData`（或 `%LOCALAPPDATA%\PasteSpan`）；
   不修改 DPAPI 文件格式和用户范围。
3. **macOS**：替换 `Applications` 中 `.app` 即可；保持 Bundle ID 与 Keychain service 不变，不改变
   `~/Library/Application Support/PasteSpan` 数据路径。
4. **协议兼容**：`pairing.toml` 的 `protocol_version`（v1/v2）、`room_id`、`device_name`、`token`、
   `devices` 字段保持向后兼容；新版本读取旧配置时不得自动删除或清空已有配对文件和 peer pin。
   重新导入 `room_id` 相同的新配对配置（例如令牌轮换或字段兼容更新）时必须保留已固定的对端公钥；
   只有切换到不同 `room_id` 或用户明确选择“解除旧公钥并重新配对”时才清除对应 pin。
   必须改变格式时提供只读旧格式 + 迁移流程，迁移成功前保留原文件。
5. **发布验收**：每次客户端发版前，用“旧版本完成配对 → 原地覆盖安装新版本 → 不重新导入配对直接
   启动并同步”做冒烟测试；若因更换签名/包名/密钥存储导致身份丢失，视为发布事故而非用户重配问题。
6. **用户不要做的事**：不要卸载重装（会清空 Android 私有数据和 Keystore 身份）、不要清理应用数据、
   不要在 Android 上用不同签名的调试包覆盖正式包、不要把 `pairing.toml` 当成可删除缓存。

满足以上条件时，客户端更新不会改变 `room_id`、令牌、设备身份密钥或已固定对端公钥，已配对设备会
在升级后自动重连，无需重新扫码或重新确认。
