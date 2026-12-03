# 发布 FastTAB 到 OpenIDEA 插件商店

目标仓库：[l0ng-ai/openidea-plugins](https://github.com/l0ng-ai/openidea-plugins)

插件 ID：`shuimo0413.fast-tab`  
源码：https://github.com/shuimo0413/openIDEA-FastTAB

> 官方只提供 **Linux** 版 `openidea-plugin`；Windows 上 `cargo install` 很重且易 OOM。  
> 推荐用仓库里的 **GitHub Actions**（`.github/workflows/release.yml`）在 Linux 上打包签名。

## 推荐流程（Actions）

### 1. 生成签名密钥（只做一次）

在任意能跑 Linux `openidea-plugin` 的环境（WSL / 云主机 / GitHub Codespace）：

```bash
curl -fsSL -o openidea-plugin.gz \
  https://github.com/l0ng-ai/openidea/releases/download/v0.1.56/openidea-plugin-linux-x86_64.gz
gunzip -c openidea-plugin.gz > openidea-plugin && chmod +x openidea-plugin
./openidea-plugin keygen shuimo0413.key
```

保存打印出的 **public key**。私钥 `shuimo0413.key` **绝不能提交到 git**。

### 2. 配置 GitHub Secret

在 https://github.com/shuimo0413/openIDEA-FastTAB/settings/secrets/actions  
新增 `OPENIDEA_PUBLISHER_KEY` = 私钥文件**全文**。

### 3. 推代码并打 tag 发版

```powershell
git add -A
git commit -m "Prepare marketplace publish (shuimo0413.fast-tab)"
git push origin main
git tag v0.1.0
git push origin v0.1.0
```

Actions 会构建、签名，并创建带 `.oiplugin` 附件的 Release；日志里有 SHA-256。

### 4. 向 openidea-plugins 提 PR

Fork https://github.com/l0ng-ai/openidea-plugins ，新增：

- `publishers/shuimo0413.toml`（本目录草稿，填入 public key）
- `plugins/shuimo0413.fast-tab.toml`（本目录草稿，填入 Release 的 sha256）

维护者合并后约一小时，OpenIDEA › Settings › Plugins › Available 可见。

## 本机备选（需已装好 CLI）

```powershell
./build.ps1
openidea-plugin pack . --key $env:USERPROFILE\.openidea\shuimo0413.key --publisher shuimo0413
Get-FileHash .\shuimo0413.fast-tab-0.1.0.oiplugin -Algorithm SHA256
```

然后手动上传到 GitHub Release `v0.1.0`。
