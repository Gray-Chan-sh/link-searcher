# Link-Searcher

> 跨平台桌面全文搜索软件 —— 快速索引、搜索您的本地文档

[![Rust](https://img.shields.io/badge/Rust-1.85+-orange.svg)](https://www.rust-lang.org)
[![Tauri](https://img.shields.io/badge/Tauri-2-blue.svg)](https://tauri.app)
[![License](https://img.shields.io/badge/License-MIT-green.svg)](LICENSE)

---

## 功能特性

### 搜索引擎

| 功能 | 说明 |
|------|------|
| **全文搜索** | Tantivy 引擎，BM25 相关性排序，毫秒级响应 |
| **中文分词** | jieba 分词，中英文混合搜索 |
| **模糊搜索** | 容错距离 1，自动纠正拼写错误 |
| **高级查询** | 通配符 `doc*`、短语 `"dog cat"`、`AND`/`OR`/`NOT` |
| **文件名搜索** | `filename:report.pdf` 语法，正则匹配任意位置 |
| **搜索建议** | 输入时自动补全，基于 content_suggest 字段前缀查询 |
| **排序** | 支持按相关性/日期/文件名/文件大小排序 |
| **分页** | 自适应窗口高度，动态调整每页行数 |
| **结果导出** | 一键导出为 CSV 文件 |

### AI 增强（可选）

在设置页「AI 服务」中**添加 AI Provider**（OpenAI 兼容网关：Ollama / OneAPI / vLLM / 各类中转均可，留空关闭），保存时自动拉取模型列表并按名字分类为 embedding / LLM，再从「当前使用」下拉框分别选择 embedding 与 LLM 模型：

| 功能 | 说明 |
|------|------|
| **语义搜索** | 搜索页「✦ 语义」开关——向量 embedding + BM25 结果**可调权重混合**（设置页「检索策略」滑杆，默认语义30%/关键词70%），搜"意思"而非仅"字面" |
| **文档摘要** | 预览面板「✦ AI 摘要」按钮，LLM 生成摘要并缓存 |
| **跨文件问答** | 浏览页多选文件后输入问题，AI 基于选中文件内容回答（RAG） |
| **AI 聊天（桌面入口已移除，后端保留）** | 多轮对话式文档检索——首问自动检索、追问换范围；回答带「检索依据」溯源面板（BM25/语义/RRF 分数 + 改写标记）+「推理过程」时间线（查询改写 → 范围解析 → 检索 → 组装 → LLM 调用全链路追溯）；检索与精读重排各阶段显示实时进度（不再长时间停在「思考中」）；中文名称词序颠倒/错别字时自动**字符共现兜底**（库里「蓝深」、你问「深蓝」也能命中） |
| **检索范围控制** | 输入 `@` 弹出文件/目录选择器、左侧树状文件浏览器/右键文件或目录一键「加入检索范围」（跨轮累计，父目录自动吞并子路径，范围条 chips 可×删除）、`@文件` 编号引用 `[N]` 进材料、`/ext:` `/date:` `/范围:` 条件命令、「仅依据文档」严格模式（范围内无命中拒绝回答） |

> **桌面 AI 聊天入口已移除（2026-12-01）**：侧边栏「AI 聊天」与搜索页「去聊天」已删除，桌面问答请使用 Chatbox 等 MCP 客户端或飞书机器人。`/chat` 路由保留，仅用于飞书回答卡片的「打开详情」深链；后端 `/api/ai/*` 与飞书 bot 不受影响。
>
> **隐私**：启用后文档文本会发送到所配置的网关。使用本地 Ollama（127.0.0.1）则内容不出本机。未配置时全部功能自动隐藏，搜索不受影响。
> **首次启用**：在设置页配置后，于索引页点击「✦ 补齐语义向量」（或跑一次扫描自动补）即可为已索引文件生成向量，**无需重新索引**。

### MCP 服务端（本地 LLM 接入）

把已索引资料以 **MCP（stdio）** 提供给本地 LLM 客户端（Claude Desktop / Cursor / LM Studio / Cherry Studio / Cline）：

| 功能 | 说明 |
|------|------|
| **六个只读工具** | 检索、按字符窗口读原文、资料库/文件列表、索引状态、检索词校验 |
| **专用只读令牌** | `mcp_api_token` 独立于 Web token，仅允许回环来源与只读路由 |
| **本地优先** | TLS 证书指纹固定、禁代理/重定向；不提供任意文件访问或写操作 |
| **一键配置** | 设置 → MCP 可复制客户端配置（不含令牌）并运行自检 |

> 使用 MCP 时 **主程序必须保持运行且 Web API 已启用**；文档内容会交给客户端模型处理，云端模型可能离开本机。

完整说明见 [`docs/MCP_SERVER.md`](docs/MCP_SERVER.md)。

### 支持的格式

| 格式 | 扩展名 | 提取方式 |
|------|--------|---------|
| PDF | `.pdf` | 文本提取 + 扫描件自动 OCR（pdftoppm 渲染 → PaddleOCR 识别）；**90°/270° 旋转扫描件自动改用 pdftoppm 纠正朝向**，并对 OCR 结果做乱码质检后回退重试 |
| Word | `.docx` `.doc` | `.doc` 经 rwml 纯 Rust 解析；`.docx` anydoc 原生解析 |
| Excel | `.xlsx` `.xls` | calamine 原生读取所有单元格 |
| PPT | `.pptx` `.ppt` | anydoc 原生解析 |
| 图片 | `.png` `.jpg` `.jpeg` `.gif` `.bmp` `.webp` `.tiff` | PaddleOCR 文字识别 |
| Markdown | `.md` | 直接读取 |
| 纯文本 | `.txt` `.csv` `.json` `.xml` `.yaml` `.toml` `.ini` `.log` | 直接读取 |
| 代码 | `.py` `.rs` `.ts` `.js` `.html` `.css` `.sql` `.sh` | 作为文本处理 |
| 未知 | 任意 | 纯文本回退尝试 |
| 压缩包 | `.zip` `.tar` `.tar.gz` `.tgz` `.tar.bz2` `.tbz2` `.tar.xz` `.txz` `.gz` `.bz2` `.xz` | 枚举条目，文本直接读，Office/PDF/图片走提取管线 |
| 音频 | `.mp3` `.wav` `.m4a` `.aac` `.flac` `.ogg` `.opus` `.wma` | SenseVoice 语音识别 + pyannote 分段 + CAM++ 说话人分离（输出段级时间戳与说话人，见下） |

### 音频输出：纯文本 / 带标签

音频的正文**始终是纯转写文本**（进全文索引、语义向量与 RAG），时间戳与说话人存在旁路列
`content_index.audio_timeline`，只在**输出**时拼成可读稿：

- **纯文本**（`.txt`）：与库中正文逐字节相同；
- **带标签**（`.md`）：每段一行，`[00:12:34 · 说话人1] 正文…`。

导出入口：预览面板「导出文字」、浏览页右键「导出文字」、Web API
`GET /api/files/{id}/export?format=raw|tagged`。只有完成分段识别/说话人分离的音频才有
「带标签」；**老音频可在「索引状态 → 维护工具 → 为音频补时间轴」分批回填**（需重新转写，
单个文件可能要几分钟，可随时停止）。

时间戳是**段级**（VAD / 说话人轮次边界，500ms 量级），不是逐字对齐 —— ASR 模型走整段解码，
sherpa-onnx 不提供 token 级时间戳。

> **ASR 引擎**：**SenseVoice**（228MB，中文/粤语更准、抗噪）是**唯一**引擎 ——
> 2026-10-23 实测同一素材上 FunASR-Nano 的中文内容只有它的 1/4.9 且带英文幻觉，
> 故整体切换、不再保留 Nano 回退。`LINK_SEARCHER_ASR_MODEL` 目前只接受 `sense_voice`。

### OCR（文字识别）

**内置 PaddleOCR 引擎**，基于 PP-OCRv5 模型 + 纯 Rust ONNX 推理（tract），零 C/C++ 依赖。发布版**不内嵌模型**：首次启动的「依赖中心」向导会从国内镜像自动下载模型（约 20MB）到数据目录；开发版直接使用仓库内 `src-tauri/models/ppocrv5`。

**自适应并发（内存压力降级）**：索引大扫描件时按**本进程占用 + 系统已用内存**自动分四档收紧并逐级恢复页窗口与 OCR 并发（正常 / 软降级 / 硬降级 / 暂停派发）。**只降并发、不改识别质量**；到暂停档只停止派发新页，在飞页照常完成，被打断的文档判失败后重试——**绝不把半篇内容当成成功**。阈值在「设置 → 索引」里可调，状态页显示当前档位，日志有 `[LOAD]` 逐次记录。

**竖排文字**：检测到的裁剪块若「高/宽 ≥ 1.5」则先逆时针旋转 90° 再送识别（对齐 PaddleOCR 官方 `get_rotate_crop_image`），流程图标签、竖排书名、竖版扫描件不再整行丢失。样例库 45 张扫描件实测识别字符 `14458 → 16037`（+11.6%），单页最多 `89 → 528` 字。实现见 `extractor/paddleocr/pipeline.rs`。

**可选 ONNX Runtime 后端**（默认 `auto`）：`config.json` 里 `ocr_backend` 可设 `auto` / `tract` / `ort`。`auto` 会查找 `onnxruntime` 动态库（`ORT_DYLIB_PATH` → `<数据目录>/runtime/onnxruntime/` → exe 同级），找到就用 ORT，找不到或版本不符**自动回退 tract**——应用不装 ORT 也能正常跑。同形状实测 det `1589→75ms`、rec `667→11ms`；端到端样例库 45 张 `390.7s → 97.0s`（4.0×），识别字符一致。需要 ORT **1.31.x**；Windows x64 可在依赖中心一键安装（**直连微软官方发布包**，约 79MB，装完自动启用）。

**宽度分桶**：识别输入不再固定 320 宽，而是按裁剪块的自然宽度落到 `[320, 480]` 两档（长行不再被压缩丢字）。同一批图实测再增 17.5% 字符、耗时仅 +3.3%；两档合计 `14369 → 18835`（+31%）。再往上加 640/800 档只多 2% 字符却多 20~45% 耗时，故默认不开。

| 引擎 | 状态 | 说明 |
|------|:---:|------|
| **PaddleOCR**（内置默认） | ✅ | PP-OCRv5 模型由首启向导/依赖中心镜像下载，支持中英文 |
| Apple Vision | ✅ | macOS 10.15+ 系统原生，ANE 硬件加速；macOS 默认引擎 |
| Windows OCR | ✅ | Windows 10+ 系统原生（语言包可用时为 Windows 默认引擎，避免调用外部 CLI） |
| Tesseract | ✅ | 备选引擎，需用户自行安装 `tesseract` CLI |

引擎优先级：平台原生（macOS Apple Vision / Windows OCR）→ PaddleOCR → Tesseract（自动降级）。配置的引擎在本机不可用时（如 Windows 上残留 macOS 默认值、PaddleOCR 模型未装）会自动回退到可用引擎。Windows 上所有外部 CLI 子进程（poppler/tesseract/ffmpeg）均以 `CREATE_NO_WINDOW` 隐藏运行，不会闪现黑色 cmd 窗口。

### 索引与监控

| 功能 | 说明 |
|------|------|
| **启动自动扫描** | 程序启动时自动对已配置目录执行增量扫描 |
| **实时文件监控** | 基于 notify，300ms 防抖，文件新增/修改/删除即时同步；目录配置变更自动触发增量扫描 |
| **索引会话日志** | 每次扫描独立日志文件（`logs/scan-{时间戳}.log`），日志页可查看历史会话 |
| **文件移位检测** | 通过 MD5 内容哈希 + 文件名/大小匹配，识别被移动的文件并更新路径（不重提取） |
| **全量扫描** | 两阶段处理（先计数后索引），超大目录 3 秒超时保护 |
| **增量扫描** | 仅处理 mtime 变化或未索引的文件 |
| **索引重建** | 清空索引和数据库，全部从头构建 |
| **批量并行索引** | Rayon `par_iter` 并行提取文本，Tantivy writer 串行写入 |
| **定期自动提交** | 每 100 个文件自动 commit，防止崩溃丢失全部进度 |
| **流式 MD5 计算** | BufReader 流式哈希，超大文件（>100MB）只读首尾 1MB |
| **内容去重** | 相同 MD5 的文件只提取一次，后续直接复用索引 |
| **扫描取消** | 支持中途取消扫描（`cancel_scan` 命令） |
| **错误分类** | 访问拒绝/解析失败/OCR 失败/超时，分别记录到数据库 |
| **数据备份** | 手动备份 / 增量备份链 / ZIP 导出(可选 AES-256 加密) / ZIP 恢复(**恢复前先指定目录落位**，可映射/移除) / 死目录重映射 |
| **提取质量体检** | 索引时自动计算质量评分（0~1），综合可打印字符比例、乱码比例、OCR 置信度、字符密度、词典命中率五个信号；低于 0.75 标记低质量 |
| **质量分布概览** | 索引状态页展示质量评分分布（绿 >0.75 / 黄 0.5~0.75 / 红 <0.5 / 灰 未评估），一目了然 |
| **低质量审计** | 一键列出低质量文件，支持按最低评分阈值过滤；可批量「重新提取」，最多 3 次，质量提升不足自动标记为「已尽力」停止重试 |
| **浏览页质量列** | 文件表格新增质量评分列，支持按质量排序和低质量筛选 |

### 文件排除

扫描时自动排除以下类型（无需手动配置）：

| 规则 | 示例 |
|------|------|
| `#` 开头 | `#temp.md` `#backup#` |
| `$` 开头 | `$recycle` |
| `.` 开头（Unix 隐藏文件） | `.DS_Store` `.gitignore` `.env` |
| `~` 开头 | `~$temp.docx` |
| `.tmp` `.temp` `.bak` `.swp` `.swo` `~` 结尾 | `data.tmp` `backup.bak` |
| 精确名称 | `.DS_Store` `Thumbs.db` `.git` `.svn` `__pycache__` |

用户可在设置中添加额外 glob 排除规则。

### 跨平台路径

文件路径在数据库和索引中存储为**相对路径**（相对于监控目录根），而非绝对路径。两个完全同步的目录在不同操作系统上可共享同一份索引数据。

### 界面

| 功能 | 说明 |
|------|------|
| **暗色模式** | 浅色 / 深色 / 跟随系统，平滑过渡 |
| **多语言界面** | 中文 / English / 日本語 / 한국어，设置页切换 |
| **搜索页** | 搜索框 + 筛选面板 + 结果列表 + 预览面板（三栏布局） |
| **浏览页** | **文件夹视图（Windows 资源管理器风格）**：直接浏览真实文件系统（能看未索引文件/空目录），前进/后退/上一级（**止步于资料库根**）、面包屑地址栏、列头排序（含**最后索引时间**）、当前文件夹筛选、双击打开、↑↓/Enter/Backspace/Alt+←→/F5、Ctrl 多选、右键菜单（打开/定位/复制路径/导出/重新索引/恢复/索引日志）、对选中文件 AI 问答；**全库关键字检索在搜索页**，两页共用预览面板 |
| **筛选面板** | 目录树筛选 + 文件扩展名筛选，支持持久化到 localStorage |
| **预览面板** | **搜索页与浏览页共用同一组件**；字号四档（12/14/16/18，记忆）、宽度可拖拽（双击复位，记忆）、展开为右侧大窗、正文单一滚动区（长文可滚到底）、**Office/`.md` 正文可切「渲染/原文」（默认渲染 Markdown：标题/加粗/表格）**、PDF 标识、OCR 文字、图片缩放、文本截断（5 万字符）、质量评分区块（含一键重新提取） |
| **键盘导航** | ↑↓ 选择结果，Enter 打开预览；焦点在搜索框时 Enter 提交搜索 |
| **分页** | 自适应表格高度动态分页，自动回第 1 页 |
| **No Results 引导** | 提供清空筛选、打开索引页等快捷操作 |
| **设置页** | 所有选项修改后自动保存，无需手动点击保存按钮 |
| **性能页** | 硬件检测（CPU 核心 / 磁盘类型 / 磁盘写入吞吐 ≈）+ 三档性能模式（保守 / 均衡 / 激进，按本机硬件自动缩放参数）+「一键优化」按硬件推荐档位（并行度 / 提交间隔 / 写入缓冲） |
| **索引状态页** | 文件数/已索引/待处理/失败统计，Recent Changes（新增/修改/删除），文件类型分布，质量体检卡片（质量分布 + 低质量审计清单 + 一键重提取） |
| **文件类型页** | 各类型依赖状态与文件数；「扫描过但不支持」区块展示白名单外扩展名（缺依赖格式可一键定位安装指引） |
| **日志查看** | 按类型筛选，支持关键字过滤，自动刷新 |
| **任务简报** | 长任务（验证索引/补齐向量/重提取）完成后，状态栏 📋 图标点亮显示摘要；点击跳转日志对应位置（自动暂停滚动） |

### 系统集成

| 功能 | 说明 |
|------|------|
| **系统托盘** | 关闭窗口默认隐藏到托盘（显示/隐藏 + 退出菜单，左键切换窗口）；托盘菜单「退出」真正退出 |
| **开机自启** | 可选（macOS LaunchAgent / Windows 启动项） |
| **命令行搜索** | `link-searcher index "keyword"`（别名 `search`） |
| **命令行扫描/监控** | `link-searcher scan [dir]` 扫描并退出；`link-searcher watch dir` 实时监控文件变更 |
| **索引健康检查** | `link-searcher health` |
| **命令行 AI 问答** | `link-searcher chat "问题"`（支持 `--scope` / `--no-llm` / `--dry-run` 等） |
| **OCR 质量体检** | `link-searcher quality backfill\|audit\|reextract` |
| **数据迁移** | 设置页一键迁移索引和数据到新目录 |
| **数据备份** | 手动备份 / 自动定时备份（**默认关闭**，需在设置页勾选「自动备份」并设间隔；应用运行期间每 60s 检查一次） |
| **飞书机器人** | **私聊**机器人问答本地私有库：**多组多轮会话**（`/sessions` 切换 / `/new` 新建 / `/rename` 命名）、`/find` 关键词搜索（结果卡自带「上一页/下一页」翻页与「✦ 语义」开关）、`/history` 召回会话全文、`/stop` 停止生成、提问新话题自动另起会话；**出站文件**（`/find` 命中卡点「发送 N」→ 图片/语音/文件发到飞书）；**上下线提示**（正常退出发「⚠️ 正在下线」，下次上线给同一批私聊补发「✅ 已重新上线」；硬杀/改设置重启不打扰）；可选**机器人自定义菜单**；仅私聊 + 白名单（fail-closed）。**完整使用手册见 [`docs/13-lark.md`](docs/13-lark.md)**；接入步骤见 [`docs/06-settings.md`](docs/06-settings.md) 步骤 12，设计与实现记录见 [`docs/LARK_BOT.md`](docs/LARK_BOT.md) |
| **远程 WebUI / API** | **默认开启**的 HTTPS 服务（axum + rustls，Bearer Token + 自签名 TLS），启动即监听 `0.0.0.0:8443`，其它机器浏览器直连；**多端可同时使用**（原"单用户 IP 排他"已废弃，现只记录在线状态；Token 是唯一门槛，请勿暴露公网；**不需要远程访问时可在设置页把绑定改为「仅本机」**）；Token 存 `config.json`（`web_api_token`，可用 `LS_WEB_API_TOKEN` 注入），设置页与 Web 端均可修改；**浏览器端不回显密钥**（显示「已设置，不回显」，不改动即保存会原样保留）；**依赖中心在 Web 端同样可用**（查看依赖状态 + 安装/取消，进度经 SSE 事件桥） |

---

## 内置 vs 外接 · 规模与硬件

### 推理放在哪：内置还是外接

「内置」= 全部在你本机完成（离线、私密）；「外接」= 通过 **OpenAI 兼容网关**（Ollama / vLLM / OneAPI / 各类中转，含局域网机器）做推理，文档文本会发往该网关。

| 组件 | 内置（默认，离线） | 外接（可选） | 说明 |
|------|:---:|:---:|------|
| 文件扫描 / 解析 / MD5 去重 / 全文索引（Tantivy） | ✅ 唯一方式 | ❌ | 本地管线，离线的核心，**不做外置** |
| 文本嵌入（语义搜索 / 向量） | ✅ 本地 BGE（CPU） | ✅ 远程 `/embeddings` | 把 `active_embedding_model_id` 指到网关即切远程，**无需改代码**；远程默认启用「**并发 + 自适应**」调优（`embed_adaptive`） |
| 重排（cross-encoder） | ✅ 本地 | ✅ 远程 `/v1/rerank` | 同上，provider 模式 |
| LLM（摘要 / RAG 问答 / 聊天） | ❌ | ✅ OpenAI 兼容 | 默认即外接；用本地 Ollama（127.0.0.1）则不出本机 |
| OCR（图像 / 扫描件） | ✅ Windows OCR / Apple Vision / PaddleOCR / Tesseract | ⚠️ 无内建远程 | 接云 OCR 需自行开发，且要上传原文，**隐私代价大** |
| 语音识别（ASR） | ✅ SenseVoice（本地） | ⚠️ 无内建远程 | 可接云 STT，同上 |

> 结论：**"模型推理"可以外接（嵌入/重排/LLM 已支持），"文件与索引管线"保持本地**。外接更推荐指向**自己的局域网 / 自建 GPU 机器**，而非公网第三方——既提速又不外泄。

#### 换嵌入模型 = 换向量空间（schema v14 起可判定）

同维度的两个模型（比如两个网关上的 `bge-m3`）**不是同一个空间**：向量还是 1024 维，
余弦照样能算，但数值没有意义。v14 起每条向量都盖了 `model_fp`
（`sha256(base_url | 模型名 | 预处理版本 | 本地模型目录哈希)`），于是：

| 语料状态 | 含义 | 语义检索 |
|------|------|------|
| `current` | 全部向量都属于当前模型 | 正常 |
| `stale` | 全部属于另一个模型（换过没重建） | **拒绝**（只返回关键词结果）|
| `mixed` | 两个以上空间混在一起 | **拒绝** |
| `legacy` | v14 之前写入，来源未知 | 允许 + 横幅提示，可「先核验再认领」或重建 |
| `empty` | 库里还没有向量 | 空 |

切换模型时会先**预览**（不写配置）再弹三选一：**取消 / 仅切换（语义检索暂停）/
切换并重建**。选「仅切换」后语义检索会停用（不是静默混算），随时可在「索引状态」
重建或认领恢复。措辞按"能确定到什么程度"分三种：两边都是本地模型 → "不一致"；
含远程网关 → "无法确认"；旧版本写入 → "来源未知"。

认领（`claim_legacy_embeddings`）不再是"用户一句话就盖章"：会先**抽样重算**——用当前
模型把同一段正文重新嵌入，与库里的历史向量比余弦（阈值默认 0.95，可用
`LINK_SEARCHER_LEGACY_FP_MIN_COS` 调整）。样本不同源时**拒绝认领并给出证据**，
只有显式传 `force=true` 才强制写。只读核验可单独调用
`verify_legacy_embeddings`（`GET /api/index/verify-legacy-embeddings`）。


### 本地推理只用 CPU（设计取舍）

- 本地嵌入走 **tract-onnx（纯 Rust、CPU-only）**；PaddleOCR / SenseVoice 同样默认 CPU。**没有 GPU 后端**。
- 这是**取舍而非缺陷**：换来实现单文件分发、不依赖 CUDA/DirectML 运行时、无驱动矩阵、完全离线。
- 代价是慢：tract 推理基本单核，因此本应用用「**并行副本**」压榨多核（设置页「嵌入并行度」，每个副本约 1GB 内存）。
- 想要 GPU：把嵌入/重排/LLM **外接**到一台带独显的机器（或云）。本机集显收益有限（与 CPU 共享内存带宽）；本地 OCR/ASR 目前无 GPU 路径。
- 例外：macOS 的 Apple Vision OCR 走 **ANE 硬件加速**（系统级）。

### 文件数量级与耗时（实测参考）

> 环境：AMD Ryzen 5 5600H（6 核 / 12 线程）、16 GB、SATA SSD、Windows；语料 **7,791 个文件**（约 2,740 docx / 1,696 pdf / ~1,556 图片 / 1,120 doc，去重后约 6.9k 唯一内容，其中含大量扫描件）。耗时以**总提取字符量与扫描件图片数**为主导，随规模大致线性增长。

| 阶段 | 7.8k 文件实测 | 说明 |
|------|:---:|------|
| 冷启动全量提取（含 OCR） | **约 1 小时 53 分 ~ 1 小时 58 分** | 7791 文件全量重提取；绝大多数时间花在**扫描件 PDF / 图片 OCR** 上 |
| 增量扫描（内容未变） | 秒级 ~ 分钟级 | 命中 MD5 去重，只更新追踪，不重提取 |
| 语义向量回填 | 单核约 **0.2 文件/s**（长文档为主），开启 4 副本约 **2–2.5×** | 与文档长度强相关；仅影响语义搜索，不影响关键词搜索 |

规模换算（经验，随语料差异较大）：
- **千级文件**：首次索引通常几分钟；回填语义向量数分钟~十几分钟。
- **万级文件**：首次索引约 1–2 小时（扫描件/大 PDF 多则更久）；回填向量数小时。
- **十万级**：建议放宽自动提交间隔、加大写入缓冲，并优先评估把嵌入外接到 GPU；关键词搜索（BM25）始终毫秒级，不受影响。

### 不同硬件的影响

| 维度 | 影响 |
|------|------|
| **CPU 核数** | 决定 Phase-1 提取并行度、OCR 并发闸门（`min(核数, 8)`）、可选嵌入副本数。核少 → 提取与嵌入都变慢 |
| **磁盘** | 类型（NVMe / SSD / HDD）会按系数缩放并行度（HDD 系数 0.35）：机械盘上**并发越高反而越慢**（寻道抖动），故自动压低 |
| **内存** | 嵌入并行每副本约 **1 GB**；16 GB 机器建议并行度 ≤ 4，紧张时调小，否则可能 OOM |
| **GPU** | 本地推理**不使用** GPU；有独显时请通过**外接**（自建 GPU 服务）获得数量级提速 |
| **平台** | macOS 的 Apple Vision OCR 走 ANE 加速（OCR 更快）；Windows / Linux OCR 为纯 CPU |
| **机械盘 / 老机器** | 性能页「一键优化」会自动判为「保守」档，压低并行度以免抖动拖慢整体 |

**调优入口**：设置页「**性能**」标签——三档性能模式（保守/均衡/激进，按本机硬件自动缩放并行度、提交间隔、写入缓冲）+「一键优化」，以及「**嵌入并行度**」（0=自动）。详见 [用户手册](docs/USER_MANUAL.md)。

---

## 快速开始

### 前提条件

- **Node.js** 20+
- **Rust** 1.85+
- **音频识别（可选）**：ffmpeg，音频转写模型在应用「依赖中心」下载（镜像优先）：**SenseVoice ~228MB**（唯一的 ASR 模型）；说话人标注另需「说话人分离模型」（~35MB，可选项）
- **Linux 额外（Debian/Ubuntu）**：Tauri 构建依赖——`libwebkit2gtk-4.1-dev`、`libgtk-3-dev`、`librsvg2-dev`、`libayatana-appindicator3-dev`、`libssl-dev`、`libsoup-3.0-dev`、`libxdo-dev`、`libgbm-dev`（缺了链接期报 `unable to find library -lgbm`）、`libpipewire-0.3-dev` 与 `clang` / `libclang-dev`（`tauri-plugin-mcp` → `xcap` → `pipewire` 的 `libspa-sys` 需要；缺 clang 时 bindgen 会报 `stdbool.h file not found`）、`build-essential`、`pkg-config`。`./scripts/setup-dev.sh` 会自动检测并安装。
- **Windows 额外**：VS Build Tools（MSVC + Windows SDK）。`cargo build` 需从 GitHub 拉 `tauri-plugin-mcp`（git 依赖）与 sherpa-onnx 预编译库——国内网络建议先跑 `scripts/setup-dev.ps1`（自动配 cargo/npm 镜像、预下载 sherpa 库），或设代理 `HTTPS_PROXY`

### 国内网络一键配置（推荐）

```bash
# macOS / Linux
./scripts/setup-dev.sh
# Windows —— 两种方式任选（bat 会自动绕过 PowerShell 执行策略）
.\scripts\setup-dev.bat
# 或 PowerShell 里直接跑 ps1（需先放行执行策略）
.\scripts\setup-dev.ps1
```

脚本会写入 cargo 国内镜像（rsproxy.cn）、项目 `.npmrc`（npmmirror）、让 git 依赖复用系统代理；并自动检测安装可选系统依赖 poppler/ffmpeg（macOS 走 Homebrew、Debian/Ubuntu 走 apt、Windows 走 winget；`--skip-system-deps` / `-SkipSystemDeps` 跳过，`--include-tesseract` / `-IncludeTesseract` 加装 tesseract）。Linux 版还会按 `pkg-config` 探测补齐 Tauri 构建依赖（WebKit/GTK/librsvg/appindicator/ssl/soup/xdo/gbm/pipewire + clang/libclang + build-essential）。Windows 版额外把 sherpa-onnx 预编译库预下载到 `third_party/sherpa-onnx` 并设置 `SHERPA_ONNX_ARCHIVE_DIR`；自动补装 Rust 与 VS Build Tools C++ 组件（cargo 构建必需，缺失时触发，UAC 弹窗点「是」即可）。

### 开发运行

```bash
git clone https://github.com/Gray-Chan-sh/link-searcher.git
cd link-searcher
./scripts/setup-dev.sh      # 可选：配镜像
npm ci
npm run tauri dev
```

> 开发版直接使用仓库内 `src-tauri/models/ppocrv5` 模型，OCR 零下载开箱可用。

> **虚拟机 / 无 GPU 环境（Linux）：窗口弹出但内容全白** —— 是 WebKitGTK 的 DMABUF 渲染器在虚拟显卡（VMware/VirtualBox、软件渲染）下不可用，**非应用缺陷**；有正常 GPU 驱动的物理机不需要设置。加环境变量即可（`WEBKIT_DISABLE_DMABUF_RENDERER=1` 与 `WEBKIT_DISABLE_COMPOSITING_MODE=1` 效果相同，取其一）：
> ```bash
> # 源码开发
> WEBKIT_DISABLE_DMABUF_RENDERER=1 npm run tauri dev
>
> # 已装包：deb 装到 /usr/bin/link-searcher；AppImage 换成文件路径
> WEBKIT_DISABLE_DMABUF_RENDERER=1 link-searcher
> WEBKIT_DISABLE_DMABUF_RENDERER=1 ./Link-Searcher_*.AppImage
> ```
> 仍白可再试 `LIBGL_ALWAYS_SOFTWARE=1`（强制软件 OpenGL）。
>
> **让双击图标也生效**：GUI 启动不继承 shell 变量，得写进 `.desktop`（`/usr/share/applications/link-searcher.desktop`，或 `~/.local/share/applications/` 下的副本）：
> ```ini
> Exec=env WEBKIT_DISABLE_DMABUF_RENDERER=1 /usr/bin/link-searcher
> ```
> 或直接关掉 VMware 的「加速 3D 图形」（虚拟机设置 → 显示器）—— 不少环境下关掉后无需任何变量。排查细节见 [安装与首次启动](docs/01-install.md) 与 [常见问题](docs/11-faq.md)。

### 构建

```bash
npm run tauri build
```

构建产物在 `src-tauri/target/release/bundle/`：
- **macOS** → `.dmg`
- **Windows** → `.msi` / `.exe`（NSIS）
- **Linux** → `.deb` / `.AppImage`

> **Linux 打 AppImage 需要 bundler 工具**（`AppRun` / `linuxdeploy` / 插件），Tauri 会从 GitHub 现下；国内网络会**卡在下载**（表现为长时间无输出，最后 `Connection reset by peer`）。设镜像即可：
> ```bash
> TAURI_BUNDLER_TOOLS_GITHUB_MIRROR=https://gh-proxy.com npm run tauri build
> ```
> `.deb` 不需要这些工具，不受影响。

> **发布版模型不在安装包内**：为控制体积，PaddleOCR（~20MB）/BGE-large（~1.2GB）/SenseVoice（~228MB）/说话人分离（~35MB）等模型均不在包内。首次启动的「初始化依赖」向导按需从国内镜像下载到数据目录（`~/Library/Application Support/link-searcher/models` 等）：PaddleOCR 与说话人分离模型走 GitHub Releases 加速镜像链（ghfast.top → gh-proxy.com → GitHub 直连兜底），SenseVoice 走 hf-mirror.com，BGE-large 走 hf-mirror.com（ModelScope 兜底）。可跳过、可稍后在设置页「依赖中心」补装。

> **模型可在线升级（不发版）**：PaddleOCR 模型由远端清单（`models-catalog.json`，raw 分支文件）驱动，依赖中心可「检查更新 → 升级 → 一键回退」，升级前会跑一次自检推理，失败保持旧版本；也可在依赖中心打开「后台自动升级」。版本化目录为 `models/paddleocr/versions/<ver>/`，老安装首次启动自动登记，不重复下载。清单格式示例见 `docs/models-catalog.example.json`，**发布侧操作手册见 `docs/MODEL_RELEASE.md`**。

---

## 技术栈

| 层 | 技术 |
|-----|------|
| 桌面框架 | Tauri 2.x |
| 前端 | React 19 + TypeScript + Tailwind CSS 4 |
| 搜索引擎 | Tantivy 0.22 |
| 数据库 | SQLite（rusqlite + r2d2 连接池） |
| 中文分词 | jieba-rs |
| OCR | PaddleOCR PP-OCRv5 + tract（纯 Rust ONNX 推理） |
| 文本提取 | lopdf / calamine / anydoc / rwml（无 LibreOffice 依赖） |
| 语音识别 | sherpa-onnx（SenseVoice ONNX int8） |
| 文件监控 | notify + notify-debouncer-full（300ms 防抖） |
| 并行处理 | Rayon |
| 图片处理 | image-rs + imageproc |

> 📚 **文档导航**
> - [用户手册](docs/USER_MANUAL.md) — 面向使用者的 13 章手册
> - [飞书机器人手册](docs/13-lark.md) — 私聊问答 / 命令 / 搜索翻页 / 发文件 / 注意事项
> - [设计手册](docs/ARCHITECTURE.md) — 面向开发者，分模块讲解设计思想、架构与复现要点
> - [检索问答流程](docs/RAG_PIPELINE.md) — 提问后系统做了什么（纯行为描述，含已知薄弱场景与排查线索）
> - [检索评测基线](docs/rag-eval-baseline.md) — 检索质量度量与变更门禁
> - [搜索 UX 实现](docs/SEARCH_UX_IMPLEMENTATION.md)

---

## 项目结构

```
link-searcher/
├── src-tauri/                 # Rust 后端
│   ├── src/
│   │   ├── main.rs            # 程序入口
│   │   ├── lib.rs             # Tauri 初始化 + 启动流程 + 命令注册
│   │   ├── boot.rs            # 启动引导（依赖自检等）
│   │   ├── process.rs         # 子进程辅助
│   │   ├── cli.rs             # 命令行接口（index/scan/watch/health/chat/quality）
│   │   ├── config.rs          # 配置文件管理
│   │   ├── state.rs           # AppState（全局状态）
│   │   ├── lark_bot.rs        # 飞书 bot 生命周期（GUI 拉起 / 优雅停机 / 重启 sidecar）
│   │   ├── lark_setup.rs      # 飞书接入自检与一键绑定（lark-cli config init）
│   │   ├── indexer.rs         # 索引服务（batch_index、流式 MD5、自动 commit）
│   │   ├── ai/                # 本地嵌入推理（local_embed）+ 模型指纹（identity）
│   │   ├── deps/              # 运行依赖模型目录/下载（PaddleOCR / BGE / SenseVoice / 说话人分离）
│   │   ├── logs/              # 日志 + 扫描会话日志
│   │   ├── search/            # Tantivy 搜索引擎
│   │   │   ├── mod.rs         # IndexManager（reader 缓存）
│   │   │   ├── schema.rs      # 字段定义 + tokenizer 注册
│   │   │   ├── indexer.rs     # 文档增删
│   │   │   └── searcher.rs    # 搜索/建议/导出
│   │   ├── db/                # SQLite 数据库
│   │   │   ├── mod.rs         # 初始化 + 迁移 + VACUUM + 清理
│   │   │   ├── tracker.rs     # 文件追踪（CRUD + 统计 + 路径迁移）
│   │   │   ├── tracker/       # content（去重缓存/质量评分）、embeddings（向量读写）
│   │   │   ├── chunks.rs      # 长文档分块
│   │   │   ├── ai_events.rs   # AI 推理事件链
│   │   │   ├── search_history.rs # 搜索历史
│   │   │   └── dir_config.rs  # 目录配置
│   │   ├── extractor/         # 文本提取
│   │   │   ├── mod.rs         # 格式路由
│   │   │   ├── ocr.rs         # OCR 引擎调度
│   │   │   ├── paddleocr.rs   # PaddleOCR 集成（模型运行期定位 + 引擎池并行）
│   │   │   ├── pdf.rs         # PDF 提取入口
│   │   │   ├── pdf/           # poppler（二进制发现）、scan（扫描件判定）、quality（文本层质量）、ocr（扫描件 OCR 管线）
│   │   │   ├── office/        # Office 提取（rwml/calamine/anydoc 原生，无外部依赖）
│   │   │   ├── image.rs       # 图片 OCR
│   │   │   ├── apple_vision.rs / windows_ocr.rs # 系统原生 OCR
│   │   │   ├── audio.rs       # 音频 STT + 说话人分离
│   │   │   ├── archive.rs     # 压缩包枚举
│   │   │   ├── quality.rs     # 提取质量评分
│   │   │   ├── lexicons/      # 质量评分词典
│   │   │   └── text.rs        # 纯文本提取
│   │   ├── scanner/           # 目录扫描 + 文件监控
│   │   │   ├── mod.rs         # full/incremental/startup_scan + handle_event
│   │   │   ├── watcher.rs     # FileWatcher（后台线程 + 有界事件队列 + 溢出补扫信号）
│   │   │   └── helpers.rs     # 排除规则 + 路径转换 + needs_reindex
│   │   ├── maintenance.rs     # 后台维护（定时扫描 / 自动备份 / watcher 溢出补扫）
│   │   ├── commands/          # Tauri IPC 命令
│   │   │   ├── search.rs      # 搜索/建议/导出/文件类型统计
│   │   │   ├── index.rs       # 索引状态/扫描/重建/取消/健康检查
│   │   │   ├── index/         # embeddings（向量回填）、verify（验证/重提取）、integrity（DB↔Tantivy 自愈）
│   │   │   ├── files.rs       # 文件列表/预览/打开/浏览
│   │   │   ├── dirs.rs        # 目录管理/目录树
│   │   │   ├── config.rs      # 配置读写/数据迁移
│   │   │   ├── settings.rs    # 设置管理
│   │   │   ├── backup.rs      # 备份恢复
│   │   │   ├── tesseract.rs   # OCR 引擎管理
│   │   │   ├── ai.rs          # AI 摘要 / RAG 问答 / 多轮聊天
│   │   │   ├── ai/            # cite（引用）、session（会话）、rewrite（改写）、retrieval（检索融合）、prompt（提示组装）
│   │   │   ├── clarify.rs     # 指代消解（State / Grounding / Resolver）
│   │   │   ├── bge.rs         # BGE 嵌入模型安装
│   │   │   ├── lark.rs        # 飞书集成命令层（策略读写/配对/自检，与 WebAPI 共用实现）
│   │   │   ├── sessions/      # 跨端会话协调（in_flight 取消注册表、lark 绑定与会话映射）
│   │   │   ├── logs.rs        # 日志命令
│   │   │   ├── helpers.rs     # 命令公共辅助
│   │   │   └── performance.rs # 硬件检测 / 自动调参
│   │   ├── webapi/            # 可选 HTTPS REST API（axum + rustls）
│   │   │   ├── mod.rs         # 服务启动 + 事件桥白名单
│   │   │   ├── auth.rs / tls.rs / static_files.rs / state.rs
│   │   │   └── routes/        # search / files / index / ai / dirs / config / settings / backup / logs / events / tesseract / lark
│   ├── lark-bot/              # 飞书 bot sidecar（独立 crate：命令解析/卡片/菜单/上下线通知；只经 webapi 访问本库）
│   ├── lark-gate/             # 飞书准入判定（独立 crate：仅私聊 + 白名单，fail-closed）
│   ├── models/                # PaddleOCR ONNX 模型（PP-OCRv5）
│   ├── capabilities/          # Tauri 权限配置
│   └── tests/                 # 集成测试 + IPC 测试
├── src/                       # React 前端
│   ├── api/                   # IPC 调用封装（search / settings / files / dirs / config / index / logs / backup / client）
│   ├── components/            # 通用组件（SearchBar / FilterPanel / PreviewPanel / ChatPanel / StatusBar / ResultList / SetupWizard …）
│   │   ├── preview/           # 预览面板的纯逻辑（字号/宽度、Markdown 渲染与高亮、图片 src，含单测）
│   │   └── settings/          # 设置页各标签页（General / Index / Deps / Docs / Ai / Backup / Performance / System）
│   ├── pages/                 # 页面（Search / Browse / DirManager / IndexStatus / Quality / LogViewer / Settings / FileTypes / AiChat）
│   ├── hooks/                 # 自定义 Hook（useSearch / useDirs / useIndexStatus / useSettings* / usePersistentState / useIsMobile / useSetup）
│   ├── utils/                 # 工具函数（+ __tests__ 前端单测）
│   ├── ai/                    # 流式状态存储（streamStore）
│   ├── theme.tsx              # 主题（浅色/深色/跟随系统）
│   └── i18n/                  # 国际化（zh / en / ja / ko）
├── assets/                    # 静态资源（字体等）
├── USER_MANUAL.md             # 用户手册（索引，正文在 docs/）
└── README.md                  # 本文件
```

---

## 测试

### 单元测试与集成测试

```bash
cd src-tauri && cargo test
```

当前测试：Rust 单元测试 `cargo test --lib` **445 passed**（2 ignored）；前端 `npm test`（vitest）**56 passed**；GUI 交互用例 **101**（`test-visual/`，见 [TEST_REPORT](docs/TEST_REPORT.md)）。

### 性能测试套件

```bash
# 运行性能测试（需先构建：npm run tauri build；<test_data_dir> 需自行准备）
./scripts/perf_scan.sh /tmp/ls-test-1k 1k-files
```

`perf_scan.sh` 输出：文件数、数据大小、索引大小、DB 大小、内存峰值/均值、采样日志。
测试期间需在 GUI 中手动添加目录并触发全量扫描，完成后按 Enter 生成报告。

### OCR 质量评估

```bash
bash scripts/eval/run_ocr_eval.sh
```

评估 OCR 提取质量：脚本自动合成为合成测试样本（内置 manifest），通过 CER（字符错误率）衡量各引擎输出质量。真实样本可放入 gitignored 的 `scripts/eval/ocr_fixtures/real/` 目录参与评估。运行需要对应 OCR 引擎可用（如 PaddleOCR 模型已下载）。

### RAG 检索评测

```bash
bash scripts/eval/run_rag_eval.sh <golden_dir>
```

评估 RAG 检索质量（Context Recall@10 / Success@10）：对 golden 标注的每个问题跑 `chat --dry-run` 并比对支撑文件命中。需要预先准备含 `docs/` 与 `golden.jsonl` 的 golden 目录（真实语料，勿提交 git），且已配置 `active_embedding_model_id`；评测结果记录到 [docs/rag-eval-baseline.md](docs/rag-eval-baseline.md)。

---

## 许可证

MIT
