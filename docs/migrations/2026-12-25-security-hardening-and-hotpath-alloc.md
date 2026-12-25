---
id: 2026-12-25-security-hardening-and-hotpath-alloc
kind: non-breaking
crates:
  - unbound-installer-cli
  - unbound-installer-pack
  - unbound-launcher
summary: 加固启动器、CLI 签名钩子与解包图标边界并消除热路径分配（PR #211），无破坏性下游 API 变更
verification:
  - cargo test --workspace
---

# 2026-12-25 启动器与解包安全边界加固及热路径分配优化

## 变更背景

PR #211（`d22520ce`）对 `unbound-installer-cli`、`unbound-installer-pack` 与 `unbound-launcher` 执行了安全边界加固与热路径分配消除，触达受控源码路径但未修改对外契约或配置格式。

## 下游影响

- **向后兼容**：无需下游仓库修改代码或配置，仅记录水位线账本以保持迁移记录完整。
