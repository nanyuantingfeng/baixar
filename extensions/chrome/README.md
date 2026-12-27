# Baixar Download Helper (Chrome / Edge / Arc / Brave 扩展)

基于 **Manifest V3** 编写的浏览器下载拦截插件，可自动接管 Chrome 系浏览器的下载请求并投递给本地运行的 **Baixar** 高速多线程下载引擎。

## 核心能力

- **无感拦截浏览器下载**：在 `chrome.downloads.onDeterminingFilename` 阶段（弹出“另存为”对话框之前）接管 HTTP / HTTPS 下载任务，提取服务端解析后的真实文件名，并自动清理浏览器原生下载条。
- **登录态与防盗链透传**：自动提取下载站点的 `Cookie`（含 `HttpOnly` 会话 Cookie）、`Referer` 与当前浏览器的 `User-Agent` 一并传给 Baixar，支持网盘、GitHub 私有制品与企业内网鉴权下载。
- **零丢包离线回退**：拦截时先暂停浏览器流并向本地 `127.0.0.1:21300` 确认投递；若 Baixar 客户端未启动，自动恢复 Chrome 原生下载，绝不丢失文件。
- **磁力链接与右键菜单**：支持直接点击网页 `magnet:?` 磁力链接投递至 Baixar，或右键任意链接 / 图片 / 音视频 / 选中文本批量发送至 Baixar。
- **快捷控制**：
  - 按住 **`⌥ Option` / `Alt`** 点击下载链接，单次跳过拦截走浏览器原生下载；
  - 点击工具栏图标可查看 Baixar 实时连接状态与下载速率、一键将当前网站加入免拦截白名单，或手动粘贴链接下载。

## 安装步骤

1. 确保运行最新构建的 **Baixar** 客户端（默认已开启本地浏览器接管服务 `127.0.0.1:21300`，可在 **设置 → 通用与外观 → 浏览器扩展接管** 中查看或设置校验密钥）。
2. 在 Chrome / Edge / Arc / Brave 地址栏打开 `chrome://extensions`。
3. 打开右上角的 **开发者模式（Developer mode）**。
4. 点击左上角 **加载已解压的扩展程序（Load unpacked）**，选择本目录 `extensions/chrome`。
