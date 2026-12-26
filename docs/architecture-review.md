# 架构审查报告（索引）

> 命名注记（2026-12-19）：产品定名 **通云梯 / CloudLadder**，程序内部短名 **`cld`**；文中 ShareClient / share-server 对应现在的 cld（cld.exe）/ cld-server。
>
> URL 注记（2026-12-19）：本文记录的是 URL 统一（`docs/http-url-plan.md`）之前的实现与验证；文中 `__api__` / `__web__` / `__share__` / `__dufs__` / `__client__` / `__ext__` 与 `dufs_sid` 均为旧前缀/旧 Cookie 名，现行规则为 `/.cld/{web,api,share,ext,health}`、客户端本机 `/local/*`、Cookie `cld_sid`，以此为准。
>
> 范围：整个仓库（`server/`、`clients/`、`scripts/`、`docs/`、`dist/`）。
> 结论分两类：**已实施**（本次直接修复）与**暂缓**（记录问题与理由，留到合适时机再做）。
>
> 结构注记（2026-12-25）：原单文件已接近 30KB 红线，按 `AGENTS.md` §5.2 拆为同名目录子文档；原章节编号（§1–§8）保持不变，文内与旧文档中的 `§n` / `docs/architecture-review.md` 引用继续有效。

## 文档导航

| 子文档 | 覆盖章节 | 内容 |
| --- | --- | --- |
| [`architecture-review/01-baseline-rounds-1-2.md`](architecture-review/01-baseline-rounds-1-2.md) | §1–§5 | 现状总览、第一轮已实施/暂缓、架构原则、第二轮审查与 `server.rs` 拆分 |
| [`architecture-review/02-round3.md`](architecture-review/02-round3.md) | §6 | 第三轮（M2 功能 / URL 统一 / 内嵌 SMB / CLI）与 R1–R4 决策落地 |
| [`architecture-review/03-round4.md`](architecture-review/03-round4.md) | §7 | 第四轮（RBAC / 数据层拆分）与 Q1–Q5 决策落地 |
| [`architecture-review/04-round5.md`](architecture-review/04-round5.md) | §8 | 第五轮（2026-12-25）：本轮小问题修复、待决策与低优先级记录 |

## 当前状态（2026-12-25）

- 前四轮记录的待决策项已全部落地或按决策保持现状（见各子文档 §5.2、§6.3、§7.2）。
- 第五轮仅处理不改外部行为的结构性问题；无阻塞性架构缺陷，剩余待决策项均为低优先级，见 [`architecture-review/04-round5.md`](architecture-review/04-round5.md) §8.2。
