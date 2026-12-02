# GitHub 源码上传流程

本文记录 Claudex Rust 上传到 GitHub 的标准流程，目标是只上传源码、测试、fixture 和必要构建文件，并让远端 Git tree 与本地快照完全一致。

当前目标仓库为 `amgsense626-dev/claudex-rust`。如果账号或仓库名改变，需要同步修改本文中的路径。

## 必须遵守的规则

- 不要把 GitHub token 写入源码、脚本、URL、命令历史或 Markdown。
- 使用 `Authorization: Bearer <token>` 调用 REST API，或者把 token 保存到系统凭据管理器。
- 上传前先检查 token 的 `X-OAuth-Scopes`。创建私有仓库和写入仓库需要 Classic PAT 的 `repo` scope。
- 大批量源码使用 Git 传输。少量单文件更新使用 GitHub Contents API。
- 上传后必须通过 GitHub API 比较远端 commit、tree SHA、文件数量、缺失文件、额外文件和二进制文件。
- `target/`、`results/`、`.work/`、`.lane/`、日志、CSV、可执行文件和测试报告不能进入源码提交。

GitHub 官方文档：

- [REST API 身份认证](https://docs.github.com/en/rest/authentication/authenticating-to-the-rest-api)
- [创建用户仓库](https://docs.github.com/en/rest/repos/repos#create-a-repository-for-the-authenticated-user)
- [Git trees](https://docs.github.com/en/rest/git/trees)
- [Git commits](https://docs.github.com/en/rest/git/commits)
- [Git refs](https://docs.github.com/en/rest/git/refs)
- [仓库内容](https://docs.github.com/en/rest/repos/contents)

## 1. 检查 token 和账号

不要把 token 直接写进脚本。下面的命令从 Windows Credential Manager 读取 token。

```powershell
$credentialInput = @"
protocol=https
host=github.com
path=amgsense626-dev/claudex-rust.git
username=amgsense626-dev

"@

$credential = $credentialInput |
    git -c credential.helper=wincred credential fill

$token = (
    $credential |
    Where-Object { $_ -like 'password=*' } |
    Select-Object -First 1
).Substring(9)
```

检查认证和 scope：

```powershell
curl.exe -sS -i `
  --max-time 60 `
  -H "Authorization: Bearer $token" `
  -H "X-GitHub-Api-Version: 2026-03-10" `
  -H "Accept: application/vnd.github+json" `
  -H "User-Agent: Claudex-Upload" `
  https://api.github.com/user
```

期望结果：

```text
HTTP/1.1 200 OK
X-OAuth-Scopes: ..., repo, ...
```

如果 `X-OAuth-Scopes` 为空，token 可以读取 `/user`，但不能创建或写入私有仓库。重新创建 Classic PAT 并勾选 `repo`。

## 2. 创建私有仓库

先检查仓库是否已经存在：

```powershell
curl.exe -sS `
  --max-time 60 `
  -H "Authorization: Bearer $token" `
  -H "X-GitHub-Api-Version: 2026-03-10" `
  -H "Accept: application/vnd.github+json" `
  -H "User-Agent: Claudex-Upload" `
  https://api.github.com/repos/amgsense626-dev/claudex-rust
```

仓库不存在时创建：

```powershell
$body = @{
    name        = "claudex-rust"
    description = "Codex Claudex Rust source"
    private     = $true
    auto_init   = $false
} | ConvertTo-Json

curl.exe -sS -i `
  --max-time 90 `
  -X POST `
  -H "Authorization: Bearer $token" `
  -H "X-GitHub-Api-Version: 2026-03-10" `
  -H "Accept: application/vnd.github+json" `
  -H "Content-Type: application/json" `
  -H "User-Agent: Claudex-Upload" `
  -d $body `
  https://api.github.com/user/repos
```

成功状态是 `201 Created`。

如果认证返回 `200`，创建仓库却返回 `404 Not Found`，先检查 scope。GitHub 对无权访问的私有资源通常也返回 `404`。

## 3. 生成源码白名单

当前本地 Git 索引是上传白名单的事实来源。以 `git ls-files` 为准，保留以下内容：

- 根目录的 `README.md`、`LICENSE`、`Cargo.toml`、`Cargo.lock`、`build.rs`、`deny.toml`、`package.json`、`.gitattributes` 和 `.gitignore`。
- 全部已跟踪的说明文档：`ARCHITECTURE.md`、`CHANGELOG.md`、`CONTRIBUTING.md`、`ACCESSIBILITY.md`、`THEME_IMPLEMENTATION.md`、`GITHUB_UPLOAD.md`、`RELEASE-NOTES-v0.2.0.md`、`BENCHMARKS.md`、`I18N.md`、`.github/CI_SETUP.md`、`baseline_data/README.md`、`rust/perf/README.md`、`rust/prompts/security_review.md` 和 `scripts/README.md`。
- `rust/` 中的源码和运行时 prompt。
- `tests/` 中的 Rust 测试、fixture 和 oracle 数据。
- `benches/`、`src/` 和必要脚本。当前没有已跟踪的 `locales/` 目录。
- `.github/workflows/` 和 `dependabot.yml`。
- `baseline_data/` 中的数据文件。
- `bin/claudex.cjs`：已跟踪的 Node 启动器，运行时查找本机构建的
  `CLAUDEX_BINARY`、`CLAUDEX_NATIVE_BINARY`，否则使用
  `target/release/claudex.exe`；它不是 Windows 二进制本身。

排除规则：

- 排除 `target/`、`results/`、`.work/`、`.lane/` 和未跟踪的 `bin/*.exe`。
- `bin/` 只保留已跟踪的 `bin/claudex.cjs`；不要上传 `claudex.exe`、
  `claudex.previous.exe` 或其他本地二进制。
- 排除 `.exe`、`.dll`、`.rlib`、`.pdb`、日志、临时文件、CSV、压缩包和测试报告。
- 排除根目录的 `$null`（0 字节误重定向产生的未跟踪文件）、`libenv_guard.rlib`
  和其他构建产物。它们不应进入上传快照。
- 排除符号链接。当前 `tests/golden/fast100/latest` 是已跟踪的 43 字节文本
  fixture，内容只是 `tests/golden/fast100/legacy_proxy_debug.log` 这个路径；
  该日志本身未跟踪。它不是符号链接；如果对象类型改变，先重新确认再上传。
- 使用临时 Git index 或隔离快照，避免修改当前工作树历史。

`.gitignore` 会忽略 `*.json`。如果证书 fixture 或测试 JSON 已被 Git 跟踪，快照构建时必须使用 `git add -f`，否则它们会被漏掉。

## 4. 创建隔离快照

本项目的 `.git` 可能处于只读沙箱中。此时在 `target/` 下创建独立快照。

```powershell
$snapshot = Join-Path (Get-Location) (
    "target\github-clean-source-" + (Get-Date -Format "yyyyMMddHHmmss")
)

New-Item -ItemType Directory -Force -Path $snapshot | Out-Null

# 将白名单文件复制到 $snapshot，并保持仓库相对路径。

git -C $snapshot init --initial-branch=main
git -C $snapshot config user.name "Codex"
git -C $snapshot config user.email "codex@local"
git -C $snapshot -c core.autocrlf=false -c core.safecrlf=false add -f -A
git -C $snapshot -c core.autocrlf=false commit -m "Initial Claudex Rust source snapshot"
```

记录本地 commit 和 tree：

```powershell
$localCommit = git -C $snapshot rev-parse HEAD
$localTree = git -C $snapshot rev-parse "HEAD^{tree}"
```

## 5. 上传源码

### 大批量源码

本项目有 800 个左右文件。使用 Git 传输完整源码，再通过 REST API 核对结果。逐个调用 Contents API 会非常慢。

```powershell
git -C $snapshot remote add origin `
  https://github.com/amgsense626-dev/claudex-rust.git

$env:GIT_TERMINAL_PROMPT = "0"

git -C $snapshot -c credential.helper=wincred push `
  --set-upstream origin main
```

禁止把 token 写入 remote URL：

```text
https://<token>@github.com/owner/repo.git
```

### 少量单文件更新

单文件或少量文件可以直接使用 Contents API。读取文件需要 `sha`，写入时把 `sha` 一并提交。

```powershell
$path = "GITHUB_UPLOAD.md"
$content = [Convert]::ToBase64String(
    [IO.File]::ReadAllBytes((Join-Path (Get-Location) $path))
)

$body = @{
    message = "docs: add GitHub upload runbook"
    content = $content
    branch  = "main"
    sha     = $existingSha
} | ConvertTo-Json

curl.exe -sS -i `
  --max-time 90 `
  -X PUT `
  -H "Authorization: Bearer $token" `
  -H "X-GitHub-Api-Version: 2026-03-10" `
  -H "Accept: application/vnd.github+json" `
  -H "Content-Type: application/json" `
  -H "User-Agent: Claudex-Upload" `
  -d $body `
  "https://api.github.com/repos/amgsense626-dev/claudex-rust/contents/$path"
```

新文件不传 `sha`。更新已有文件必须传当前 blob `sha`。

### 全量 REST API 流程

需要完全使用 Git Data API 时，顺序如下：

1. `POST /git/blobs` 创建 blob。
2. `POST /git/trees` 创建 tree，已有仓库时设置 `base_tree`。
3. `POST /git/commits` 创建 commit，已有历史时设置 `parents`。
4. `PATCH /git/refs/heads/main` 把分支移动到新 commit。

创建 tree 的每个 entry 至少包含：

```json
{
  "path": "rust/path/to/file.rs",
  "mode": "100644",
  "type": "blob",
  "sha": "<blob-sha>"
}
```

更新分支时设置 `force: false`，并在更新前重新读取分支 SHA，避免覆盖并发提交。

## 6. 通过 API 校验

读取远端分支：

```powershell
$ref = Invoke-RestMethod `
  -Uri "https://api.github.com/repos/amgsense626-dev/claudex-rust/git/ref/heads/main" `
  -Headers @{
      Authorization          = "Bearer $token"
      "X-GitHub-Api-Version" = "2026-03-10"
      Accept                 = "application/vnd.github+json"
      "User-Agent"           = "Claudex-Upload"
  }
```

读取 commit 和递归 tree：

```powershell
$commit = Invoke-RestMethod `
  -Uri "https://api.github.com/repos/amgsense626-dev/claudex-rust/git/commits/$($ref.object.sha)" `
  -Headers $headers

$tree = Invoke-RestMethod `
  -Uri "https://api.github.com/repos/amgsense626-dev/claudex-rust/git/trees/$($commit.tree.sha)?recursive=1" `
  -Headers $headers
```

校验项：

```text
remote branch SHA == local commit SHA
remote commit tree SHA == local tree SHA
remote file count == local file count
missing files == 0
extra files == 0
changed modes/types/SHA == 0
binary and report files == 0
```

只有全部通过后才认为上传完成。

## 7. 常见错误

### `404 Not Found`，但 `/user` 返回 `200`

原因通常是 token scope 不足，或者目标私有仓库不存在。检查 `X-OAuth-Scopes` 是否包含 `repo`。

### Classic PAT 不能创建仓库

确认使用的是 Classic PAT，并勾选 `repo`。Fine-grained token 需要仓库创建权限和正确的资源所有者。

### `schannel: SEC_E_NO_CREDENTIALS`

当前执行环境限制 Windows TLS 凭据访问。改用可联网的 GitHub API/Git 执行环境，并把凭据放入 Credential Manager。不要为了这个错误复制整个浏览器 Cookie 数据库。

### `.git/objects: insufficient permission`

当前项目的 `.git` 是只读的。在 `target/` 下创建隔离快照，用快照仓库上传。

### Git 忽略了测试 JSON

使用 `git add -f`。如果使用临时 index，空 index 会把这些文件重新视为未跟踪文件，普通 `git add` 会再次受 `.gitignore` 影响。

### 远端出现无关 Markdown、日志或二进制

不要直接在原有脏历史上继续追加。重新生成白名单快照，通过 API tree 对比确认后替换远端源码快照。强制替换只能使用 `--force-with-lease`，并且必须先确认远端 head 没有其他人新增的提交。

## 8. 当前仓库记录

```text
Repository: amgsense626-dev/claudex-rust
Visibility: private
Default branch: main
Initial source snapshot: 1dfdef895934a2bdb86fde094f55989b379670b1
Initial source tree: dc5b0534c9fb23d9d56619edec453429e22c4466
Source files: 801
```

源码快照与本地工作树分离。上传完成后，本地未提交修改仍然保留。
