# remem｜Claude Code 与 Codex 的本地优先记忆系统

> 新开一个 coding-agent 会话，不用再从头解释项目。

语言　[English](README.md) | **简体中文**

`remem` 会自动捕获、提炼、搜索并注入 Claude Code 和 OpenAI Codex CLI 的
工程记忆。项目决策、Bug 根因、开发模式和偏好通过 hooks、MCP、
CLI 与本机 REST API 持续回到后续会话。

[![CI](https://github.com/majiayu000/remem/actions/workflows/ci.yml/badge.svg)](https://github.com/majiayu000/remem/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/majiayu000/remem?sort=semver)](https://github.com/majiayu000/remem/releases/latest)
[![crates.io](https://img.shields.io/crates/v/remem-ai)](https://crates.io/crates/remem-ai)
[![npm](https://img.shields.io/npm/v/%40remem-ai%2Fremem)](https://www.npmjs.com/package/@remem-ai/remem)
[![License MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)

![Remem 记忆接续演示](assets/remem-recall-demo.gif)

*一个新的 Claude Code 会话直接找回之前的根因、commit 和待办，并附上记忆引用。*

## DeepSeek Harness

可选的 [DSH 薄适配插件](plugins/dsh-remem/README.md) 调用现有 CLI 注入项目
记忆并捕获实时提示、助手文本与工具结果。已发布的
`@remem-ai/dsh-remem@0.1.0` 面向 DSH 0.2.1-rc.5 与 Cordis 4.0.5。它的 DSH
peer 是精确版本，其他 DSH 版本（包括更新的 0.2.2 预发布）的插件管理器会拒绝
安装，升级 DSH 后插件也不再加载，请把 DSH 固定在 0.2.1-rc.5。需要 remem 0.7.0 或更高版本（首个包含 DSH 宿主适配的发布）。安装方式与
宿主限制见插件 README。

仅有助手陈述支持的候选记忆保留待审；没有独立佐证时不能自动晋升。
DSH 工具保留真实名称，均按外部证据处理，不能仅凭名称自动晋升。超大提示、
助手消息、轮次总结和工具观察会按完整 JSON 字节预算投影，并保留明确省略标记。

## remem 能带来什么

- 自动捕获会话，并在后台用 LLM 提炼长期记忆。
- Claude Code 与 Codex 共用一份项目级本地记忆。
- 决策、Bug 修复、架构说明、偏好和原始会话证据都可以搜索。
- 每条记忆带有来源、时效状态、审核和注入记录。
- 新安装默认使用 SQLite 与 SQLCipher 加密；密钥文件与数据库放在同一目录（见“安全与隐私”）。
- MCP、CLI 和带认证的本机 REST API 共用同一套 Rust runtime。

remem 优先保证记忆质量。自动 hook 捕获承担主要工作，手动
`save_memory` 用于及时补充重要决策。

## 五分钟安装

### Homebrew

```bash
brew install majiayu000/tap/remem
"$(brew --prefix remem)/bin/remem" install --target codex
```

Claude Code 使用 `--target claude`。`--target all` 会配置所有已知 host，
其中也包括平台支持时的 Cursor v1。

### 独立安装脚本

```bash
curl -fsSL https://raw.githubusercontent.com/majiayu000/remem/main/install.sh | env REMEM_NO_CONFIG=1 sh
~/.local/bin/remem install --target codex
```

### npm 或 Cargo

```bash
npm install -g @remem-ai/remem
# 或
cargo install remem-ai --bin remem

remem install --target codex
```

GitHub Release 也提供带校验和的 macOS、Linux x64/arm64 二进制。系统里尽量
只保留一个 `remem`。hooks 和终端若解析到不同副本，`remem doctor` 会给出警告。

各安装渠道的升级方法、平台边界、PATH 漂移和手动安装说明见
[安装与升级指南](docs/installation.md)。插件和运维材料可以继续从
[文档导航](docs/README.md)进入。

## 验证安装

重启刚配置的 coding agent，然后运行下面的命令。

```bash
remem doctor
remem status
remem search "last decision"
```

Claude Code 或 Codex 安装正常时，remem 会在 SessionStart 注入相关项目记忆，
并在 Stop 后排队提炼本次会话。Codex 还会通过 `UserPromptSubmit` 捕获每个 prompt，
并提供紧凑的可选记忆候选。`remem doctor` 会检查 schema、加密密钥、数据库、
hooks、MCP 注册、worker 和常见的安装路径漂移。

在 Unix 系统上，设置 `embeddings.provider = "off"` 后，Claude Code 和 Codex
的 SessionStart hook 可按需启动本地进程，复用一个数据库连接和最近一次检索结果。
进程通过私有数据目录下的 `.context.sock` 通信，空闲五分钟后退出。其他连接
写入后缓存失效，每个会话仍独立判断是否注入并记录审计。进程不可用时，hook
会在当前命令中完成处理。

在 macOS 上，新启动的本地进程和直接执行的 SessionStart 都会根据上次访问的位置预读磁盘页。
`context-pages-*` 文件沿用数据库的加密策略，只保存项目摘要和磁盘位置。
首次访问项目可能稍慢。每次检索和审核仍以当前数据库为准。

worker 正在写入时，hook 会更频繁地尝试获取写锁，利用两次事务之间的短暂空档。
如果写锁持续被占用，单次锁冲突仍可能等待约 5 秒，超时会返回数据库忙的错误。

hook 退出后，已提交的记录可能仍在 `remem.db-wal` 中。Unix 上复用连接的进程会在返回结果后按需写回。
在 macOS 上，两种路径都会在待写回帧数停止增长 10 秒后尝试写回。
如果其他写入者已减少积压，或积压达到 65,536 帧，会提前尝试。长时间读取可能推迟写回。请保留数据库及其附属
文件，用 `remem admin backup` 生成一致的备份。只复制主库可能漏掉刚提交的记录。

仓库贡献者可运行[隔离的可执行 smoke fixture](scripts/ci/smoke_sessionstart_context_gate.sh)，
验证重复 SessionStart 注入抑制。

下面的命令可以只读检查当前记忆状态。

```bash
remem doctor truth --cwd .
```

## Host 支持范围

| 能力 | Claude Code | Codex CLI | Cursor v1 |
|---|---|---|---|
| MCP 记忆工具 | 支持 | 支持 | macOS/Linux 支持 |
| SessionStart 注入 | 支持 | 支持 | 不支持 |
| 自动会话记忆 | 支持 | 支持，基于 Stop，默认低噪音 | v1 安装器不会启用 |
| 工具事件捕获 | 安装 hooks | 默认没有高频 Bash hook | runtime 命令存在，但不安装 hook |
| 编译后的命令规则 | Bash 可选 warn/block | 不支持 | 不支持 |
| Windows | 支持 | 支持 | 不支持 |

Cursor v1 安装器只注册 MCP。已经验证的 `observe` 和 `summarize` runtime
命令可以使用，但 `remem install --target cursor` 不会安装自动捕获 hook，也没有
SessionStart 注入。

仓库还带有 Codex plugin wrapper。安装本地插件 runtime 和显式启用 hooks 的方法
见 [plugins/remem/README.md](plugins/remem/README.md)。

## 为什么还要保留内置 memory 文件

`MEMORY.md`、`CLAUDE.md` 和 agent instruction 文件适合少量、稳定、每次都应该
看到的规则。remem 负责数量更大、变化更快、需要来源证据的工程历史。

| 使用场景 | 内置文件 | remem |
|---|---|---|
| 稳定项目规则 | 很适合 | 支持 |
| 自动捕获会话 | 需要手工维护 | hooks 自动处理 |
| 搜索旧决策的原因 | 受加载文本限制 | 支持 curated 与 raw search |
| 分支、时间和过期状态 | 手工处理 | 内置支持 |
| 来源与注入审计 | 依赖 Git 历史 | 数据库审计 |
| 审核、抑制与生命周期治理 | 手工编辑 | 有专门命令 |

两者可以同时使用。简短规则留在原生文件里，决策、失败证据和持续变化的项目
状态交给 remem。

更广泛的同类工具对比保留在带日期的
[memory 工具调研](docs/research/claude-memory-mcp-ecosystem-2026-03.md)中。

## 工作方式

```text
Claude Code / Codex hooks
          |
          v
append-only captured_events ledger
          |
          v
合并后的后台 extraction 与 session rollup
          |
          v
受治理的 candidate -> curated memory + workstream + raw archive
          |
          v
FTS、entity、temporal、vector、graph 与可选本地 reranker
          |
          v
有预算、有来源的 SessionStart context
```

hooks 完成可靠捕获或入队后就会返回。后台 worker 负责提炼、candidate 治理、
压缩、检索增强和生命周期清理。MCP、CLI、REST 与 SessionStart 使用同一份本地
存储和治理模型，但各自应用不同的 eligibility policy。显式检索是检查与恢复
surface，因此可能返回带 `legacy_unverified` 标签的 memory；默认 SessionStart 与
CurrentTruth 会隔离这些记录，并留下原因。

`remem worker --once` 每次最多接收 4 个可能使用模型的工作项，在 180 秒后停止
接收新工作。它还能额外检查最多 8 个等待记忆提取或人工审核的图谱任务，随后继续
处理其他阶段和队列。等待中的任务保留重试次数，5 分钟后可再次检查。
Dream 每处理一组记忆占用一个名额。每组的处理决定单独保存，剩余组留在原任务中，
下一次运行可以接着处理。

worker 安排每日清理时，会开始分批合并记忆全文索引。常驻 worker 每分钟
最多推进一次，单次运行的 worker 最多推进一步。SQLite 保留合并进度，
会话 hook 无需等待整次合并。

工具事件或 Stop 写入数据库失败时，hook 会把当前记录暂存到本地。运行
`remem worker --once` 会从每个暂存队列各取最多 8 条恢复，常驻 worker
每分钟检查一次。连续 5 次恢复失败或记录无法解析时，worker 会记录错误，
并把原始证据留在数据目录下的 `capture-spill.dead.jsonl` 或
`summary-hook-spill.dead.jsonl`，供排查。

`remem status --json` 的 `capture_pipeline.extract_pending_by_kind`
按任务类型列出积压。重试中的任务也可能已到可执行时间。多个事件可以合并到
同一个任务，因此最早的任务创建时间不能直接当作事件等待时间。

用 `remem cleanup --dry-run --audit-retention --json` 可以只读统计超过
保留期（默认 30 天）的未注入候选，以及其中仍被使用记录、反馈或保留的
Bundle 引用的条数。这个命令需要扫描历史审计，不会删除数据。

按 `injection_run_id` 可以查到一次注入的全部候选。SessionStart 和
UserPromptSubmit 的会话键与事件键保持原样。`remem doctor --json`
只扫描一次候选明细来统计各类分布。同一次诊断中的多项检查共用一份系统统计。

模型生成的内容要经过来源支持、secret、instruction pattern、scope 和生命周期
检查。没有通过的内容会被丢弃或进入 review，并留下可以诊断的原因。

模块边界和当前数据流见 [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)。

实验性的 MCP `context_bundle` 向显式调用者开放带版本和预算的 compiler。
实验性的 `remem context-plan` 可以输出一次请求对应的 retrieval plan。两个
opt-in 接口分别由 [Context Bundle](docs/specs/GH932/PRODUCT.md)和
[retrieval router](docs/specs/GH934/PRODUCT.md)契约跟踪。

默认 Codex 集成保持低噪音：`SessionStart` 提供稳定上下文，
`UserPromptSubmit` 提供紧凑候选索引，`Stop` 排队后台总结。候选只包含 ID、标题、
状态、召回原因、预计读取成本和详情查询提示，不预载记忆正文。模型可以忽略、
打开候选或继续搜索。首个 prompt 最多还会获得两个连续性锚点，因此“继续”不依赖
词面命中。现有 hybrid RRF 负责候选排序，不用最终置信阈值替模型判断相关性。
自动提炼会要求标题简短、具体，避免重复项目名前缀，已有标题保持原样。

可选的宿主侧栏命名习惯是 `MMDD｜TYPE｜Topic`，如 `0908｜FIX｜修复解析器`。
如果使用宿主支持的批量改名流程，先预览再应用。它只整理宿主侧栏；Remem 不改写
宿主会话标题，也不把标题当作意图覆盖，仍以自身结构化字段为准。

本地应用的 Sessions 页显示标签或明确的 Abstain，并按意图和浏览器本地时区创建日期
筛选。Sessions 与 Workstreams 均支持填写 ID 后预览 Before/After，确认后原子
应用并记录审计；空字段表示明确清空。人工修正及清空会跨后续自动摘要保留，
workstream 身份和别名保持稳定。详见[操作说明](plugins/remem/apps/remem/README.md)。

## 常用流程

### 检索与查看

```bash
remem search "database encryption"
remem search "deployment decision" --branch main --explain
remem show <memory-id>
remem why <memory-id>
remem current <state-key>
```

agent 通过 MCP `search` 取得简短结果，再用 `get_observations` 读取选中的细节。
curated memory 没有找到精确对话证据时，再查询 raw archive。

```bash
remem raw search "exact phrase" --since 2026-06-01 --json
```

读取精确会话前，先列出带 host 绑定的完整会话：

```bash
remem raw sessions --latest 20 --json
remem raw messages --host codex-cli --source-root local \
  --project "/path/to/project" --session-id SESSION_ID --json
remem ingest-sessions --root codex-cli:archive=/path/to/sessions --json
```

默认扫描 `$CLAUDE_CONFIG_DIR/projects` 和 `$CODEX_HOME/sessions`；未设置时，
分别使用 `~/.claude` 和 `~/.codex` 下的对应目录。显式设置为空会报错；
显式指定的会话目录不存在或不可读也会报错，只有未设置时的默认目录可以缺省。
`--root` 仍支持自选目录，批量扫描会跳过下级 `subagents` 目录。
Codex 会话模式按原生来源判断：IDE 归入交互，明确的 `exec` 即使来自 Desktop
也归入 `unattended`，subagent 标记优先。来源标签无法证明会话由谁发起。
已保存的旧模式会在核对原有分类证据后升级一次；真实的来源冲突仍使整批失败。
此次新增 v093 数据库列：升级前保留数据库备份，旧二进制无法打开升级后的 schema。
原始消息身份和导入游标保持不变。

把同一条 `raw sessions` 摘要中的 `host`、`source_root`、`project` 和
`session_id` 原样传给 `raw messages`。旧脚本必须补上必填的 `--host`，并把
`--root LABEL=PATH` 改成 `--root HOST:LABEL=PATH`；`raw reconcile` 使用相同
格式。JSON 信封会报告 `excluded_legacy_rows`、`excluded_legacy_sessions` 和
`excluded_legacy_identities`。每条会话还带有可空的 `mmdd`、`session_intent`、
`session_topic`、`display_label` 和 `session_intent_source`：`mmdd` 由创建时间
按本机本地时区推导；可在 `config.toml` 设置 `session_labels.timezone`，或设置
`REMEM_SESSION_LABEL_TIMEZONE` 为 `UTC` 或 `+08:00` 这类固定偏移来固定时区。
时区每个进程读取一次，`mmdd` 在读取时计算，不改写已存储的数据；完整 `{MMDD}｜{INTENT}｜{topic}` 标签只在 intent 和 topic
都已知时出现。Stop 摘要可用 `summary` 来源写入这些字段；未知、空、过长或被脱敏
的值会弃权，而不是阻断整次摘要。listing 仍返回健康会话，`--latest N` 只从健康
会话里取最新 N 条，未解决行既不会中断 listing，也不会占用 latest 名额。用信封
里的 `source_root` / `project` / `session_id`（以及已知的 `host`）去检查或修复
这些行；对跳过选择器的精确 `raw messages` 仍然 fail-closed。不要对 ingest 无法
认领的行执行 re-ingest。
`HOST` 只能是 `claude-code` 或 `codex-cli`，`LABEL` 会持久化为
`source_root`。Cursor snapshot 证据需要手动配置并验证
`remem summarize --host cursor` Stop 集成；文件系统 `--root` 摄取和对账会
明确拒绝 `cursor`。

### 审核与治理

```bash
remem review list
remem review approve <candidate-id>
remem memory suppress memory:<id> --reason "no longer relevant"
remem govern --action stale --dry-run --json <id>
```

写入型治理命令会按风险提供预览、明确确认或 review 边界。最新参数以
`remem <command> --help` 为准，README 不再手工复制整份命令表。

MCP 工具使用同一份本地存储，但有更严格的线契约。规范入口是
[GH981](docs/specs/GH981/PRODUCT.md)，并包含 #1061 的变更与范围边界：

- `save_memory`：已知调用 host 时传入 `host`。省略时记为 `unknown`，不会推断成
  `codex-cli`。
- `govern_memory`：先 `dry_run`，预览 ID 以及该治理事务里加载到的当前版本。
  正式写入必须为每个 ID 提供 `expected_versions`，并带上
  `confirm_destructive=true` 和明确 reason。
- `recall_user_context`：必须提供 `project` 或 `cwd`。服务器不会用自身进程的
  工作目录推断范围。

### 配置 Memory AI 与检索

```bash
remem config show
remem model current
remem model use balanced --dry-run
remem embedding status
remem embedding download --model multilingual-e5-small
remem embedding backfill --limit 1000
```

`auto` embedding 不会因为环境里碰巧存在 `OPENAI_API_KEY` 就发起远程请求。
经过验证的本地模型可以选择安装，也可以继续使用带明确标签的 feature-hash
fallback。第二阶段本地 reranker 同样是可选能力，配置前保持关闭。

详细说明见[当前配置入口](docs/README.md#configuration)、
[本地 embedding 契约](docs/specs/local-semantic-embedding/PRODUCT.md)，以及
`remem config`、`remem embedding`、`remem reranker` 的命令帮助。

### 在数据库之外查看或共享记忆

<!-- remem-doc-contract:current-project-export:start -->
```bash
remem sync-memory --cwd .
remem export --markdown --output ./remem-memory
remem export --pack .remem-pack
```
<!-- remem-doc-contract:current-project-export:end -->

Markdown mirror 可以人工编辑。Project memory pack 是确定性、可提交到 Git 的
导出格式，import 会处理来源、冲突和 quarantine。继续阅读
[memory 使用指南](docs/memory-usage-guide.md)和
[project memory pack 契约](docs/specs/project-memory-pack/PRODUCT.md)。

## 证据与评测

仓库内的 public suite 分开记录 memory-system capability evidence 和
coding-agent outcome evidence。可以运行下面的验证命令。

```bash
cargo run -- bench verify --root eval/public --json-out /tmp/remem-bench-verify.json
```

当前 public report 不能用于对外 benchmark 声明，并明确标记为
`directional_only_no_public_claim`。历史隔离
coding baseline 可以用于工程分析，但其中的预载 memory condition 不能和当前
SessionStart 检索路径直接比较。

复现命令、artifact schema、claim 边界和门禁由下面几个页面维护。

- [eval/README.md](eval/README.md)
- [eval/public/README.md](eval/public/README.md)
- [eval/coding-bench/README.md](eval/coding-bench/README.md)

没有 checked-in report 的本地数字不再放进 README。

## 安全与隐私

- 新安装会在同一数据目录（`~/.remem` 或 `REMEM_DATA_DIR`）创建 SQLCipher
  加密数据库（`remem.db`）和随机密钥文件（`.key`）。静态加密只保护单独拷走的
  数据库文件；能读取整个数据目录或以你的用户身份操作的人可以同时拿到密钥。
  `REMEM_CIPHER_KEY` 可在运行时提供密钥，但 `remem install` 仍要求 `.key` 文件存在。
- 在 Unix 上，数据目录设为 `0700`，密钥文件以 `0600` 创建；其他平台依赖用户目录的默认权限。
- REST API 只绑定 `127.0.0.1`，并要求 bearer token。
- hook 捕获的事件预览会在持久化之前清理敏感内容。
- candidate 和注入内容都要经过 secret 与 poisoning defense。
- `remem doctor` 可以报告加密、明文残留、schema 与审计故障，不打印记忆正文。

安全报告方式和政策见 [SECURITY.md](SECURITY.md)。
[SQLite tuning](docs/specs/GH949/PRODUCT.md)与
[memory poisoning defense](docs/specs/memory-poisoning-defense/PRODUCT.md)的运维契约
放在独立文档中维护。

## REST API

```bash
remem api --port 5567
TOKEN=$(cat ~/.remem/.api-token)
curl -H "Authorization: Bearer $TOKEN" http://127.0.0.1:5567/api/v1/health
curl -H "Authorization: Bearer $TOKEN" http://127.0.0.1:5567/api/v1/capabilities
```

client 应通过 `/api/v1/capabilities` 判断能力。当前 endpoint 与兼容性契约见
[docs/specs/SPEC-web-api.md](docs/specs/SPEC-web-api.md)。

## 文档导航

[docs/README.md](docs/README.md) 是安装、配置、记忆生命周期、检索、治理、
API、插件、运维、架构和评测材料的跳转页面。

下面列出常用入口。

- [架构与数据流](docs/ARCHITECTURE.md)
- [Memory 使用指南](docs/memory-usage-guide.md)
- [Memory 生命周期](docs/memory-lifecycle.md)
- [Codex plugin](plugins/remem/README.md)
- [REST API 契约](docs/specs/SPEC-web-api.md)
- [当前 spec 索引](docs/specs/README.md)
- [Changelog](CHANGELOG.md)
- [参与贡献](CONTRIBUTING.md)

同时跑多个 Agent？[Fibo](https://github.com/majiayu000/fibo) 是一个独立的 macOS
工作台，让它们的终端一直跑着，并显示哪个会话在等你。它不依赖 remem。

## 卸载

先预览，再移除 host hooks 和 MCP 注册。这个过程不会删除记忆。

```bash
remem uninstall --dry-run
remem uninstall
```

加密数据库会保留在配置的 `REMEM_DATA_DIR`。确实需要移除本机数据时，先备份，
再人工删除该目录。普通文件删除只能移除 remem 的本地数据，并不保证从文件系统
快照、备份或底层存储介质中安全擦除这些数据。

## License

MIT

## 为什么没记住

```bash
remem doctor memory "原话片段" --cwd .
remem doctor memory --host codex-cli --source-root local \
  --project PROJECT_KEY --session-id SESSION_ID --json
```

一个只读报告串起采集、提炼、审核、当前有效性和上下文审计。会话标识从
`remem raw sessions --json` 原样复制；`--injection-run-id RUN_ID` 可指定目标
上下文轮次。JSON 每类最多保留 20 条并标记截断；终端显示各来源的保留条数、
已有状态及前三条样本，完整保留证据可用 `--json` 查看。没有命中或审计就显示未知，
不会猜测“没采集”或丢弃原因；问题查询结合原始搜索与原文匹配，改写问法
没有结果时可用原话片段或精确会话。详见[合同](docs/specs/memory-diagnosis/PRODUCT.md)。

Remem 帮助 Agent 继续工作，Refine 帮助人检查和复用知识，agent-sessions
解析原始格式；共用会话来源标识、内容指纹及现有 commit/session 证据，避免重复采集。
