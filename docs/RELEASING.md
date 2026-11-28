# Releasing TabTile

[中文](#发布流程)

Pushing a version tag runs `.github/workflows/release.yml`, which builds every release file and creates a **draft** release. Nothing becomes public until the draft is published on GitHub.

## One-time setup

The macOS app is signed with the project's own certificate. Create it once on a Mac and export it:

```sh
scripts/mac-selfsign-setup.sh --export ~/TabTile-signing
```

Add the two exported files as repository secrets. Pipe them in so their contents never appear in the terminal:

```sh
base64 -i ~/TabTile-signing/TabTile-Signing.p12 | tr -d '\n' | gh secret set MACOS_SIGNING_P12_BASE64
gh secret set MACOS_SIGNING_P12_PASSWORD < ~/TabTile-signing/TabTile-Signing.p12.password
```

Keep using the same certificate for every release. macOS ties the Accessibility permission to the signing certificate, so a new certificate makes users grant the permission again after they upgrade.

## Cutting a release

1. Set `version` in the root `Cargo.toml`, run `cargo update --workspace` to refresh `Cargo.lock`, then commit and push to `main`.
2. Wait for CI on `main` to pass. The release workflow does not run tests, and CI does not run on tags, so only tag a commit whose CI passed.
3. Tag that commit and push the tag. Use `v<version>` for a release, or `v<version>-rc.<n>` for a release candidate, which becomes a draft prerelease. `scripts/release-version.sh` rejects a tag that does not match the version in `Cargo.toml`.

   ```sh
   git tag v1.2.0 <commit>
   git push origin v1.2.0
   ```

4. The workflow builds:
   - `TabTile-<version>-macos-universal.dmg`, a universal app signed with the project certificate and not notarized;
   - `TabTile-<version>-windows-<x64|arm64>-setup.exe` and `TabTile-<version>-windows-<x64|arm64>.zip`, which are not code-signed;
   - `SHA256SUMS.txt`.

## Before publishing

1. Download the draft's files and run `shasum -a 256 -c SHA256SUMS.txt`.
2. On macOS, install over the previous version and confirm the layout shortcuts still work without granting Accessibility again.
3. On Windows, run the installer while TabTile is running. It closes the running copy. Start TabTile again and confirm your settings are kept.
4. Publish the draft on GitHub, or run `gh release edit v<version> --draft=false`.

When a release candidate is no longer needed, delete it together with its tag: `gh release delete v<version>-rc.<n> --cleanup-tag`.

---

# 发布流程

推送版本标签时，`.github/workflows/release.yml` 会构建全部发布文件，并生成一个**草稿** Release。在 GitHub 上发布草稿之前，不会公开任何内容。

## 一次性准备

macOS 应用用项目自己的证书签名。在 Mac 上生成一次并导出：

```sh
scripts/mac-selfsign-setup.sh --export ~/TabTile-signing
```

把导出的两个文件添加为仓库密钥。用管道传入，内容不会出现在终端里：

```sh
base64 -i ~/TabTile-signing/TabTile-Signing.p12 | tr -d '\n' | gh secret set MACOS_SIGNING_P12_BASE64
gh secret set MACOS_SIGNING_P12_PASSWORD < ~/TabTile-signing/TabTile-Signing.p12.password
```

每个版本都要用同一张证书。macOS 的辅助功能授权和签名证书绑定，换了证书，用户升级后就要重新授权。

## 发布新版本

1. 修改根目录 `Cargo.toml` 里的 `version`，运行 `cargo update --workspace` 更新 `Cargo.lock`，提交并推送到 `main`。
2. 等 `main` 上的 CI 通过。发布工作流不跑测试，推送标签也不会触发 CI，所以只给 CI 已通过的提交打标签。
3. 给这个提交打标签并推送。正式版用 `v<版本>`，候选版用 `v<版本>-rc.<n>`，候选版会生成草稿预发布。标签与 `Cargo.toml` 里的版本不一致时，`scripts/release-version.sh` 会拒绝构建。

   ```sh
   git tag v1.2.0 <提交>
   git push origin v1.2.0
   ```

4. 工作流会生成：
   - `TabTile-<版本>-macos-universal.dmg`：通用版本，用项目证书签名，没有经过 Apple 公证；
   - `TabTile-<版本>-windows-<x64|arm64>-setup.exe` 与 `TabTile-<版本>-windows-<x64|arm64>.zip`：没有代码签名；
   - `SHA256SUMS.txt`。

## 发布前检查

1. 下载草稿里的文件，运行 `shasum -a 256 -c SHA256SUMS.txt` 核对。
2. 在 macOS 上覆盖安装旧版本，确认布局快捷键仍然可用，不需要重新授权辅助功能。
3. 在 Windows 上，趁 TabTile 正在运行时运行安装程序。安装程序会关闭正在运行的程序。再次打开 TabTile，确认原有配置仍在。
4. 在 GitHub 上发布草稿，或运行 `gh release edit v<版本> --draft=false`。

不再需要候选版时，连同标签一起删除：`gh release delete v<版本>-rc.<n> --cleanup-tag`。
