# Changelog

## [0.8.9](https://github.com/jjdufu/x-loadgen/compare/v0.8.8...v0.8.9) (2026-12-15)

### Features

* **engine,db,api,web:** 重构 Run 级 QPS/并发爬坡调度、支持多阶梯爬坡与动态流量衔接 ([c3a2d1f](https://github.com/jjdufu/x-loadgen/commit/c3a2d1f430962149e19cfad81a9bdc31d10963bb))

## [0.8.8](https://github.com/jjdufu/x-loadgen/compare/v0.8.7...v0.8.8) (2026-12-12)

### Features

* **engine,db,api,web:** 优化 Token 软过期抖动刷新并支持压测请求载荷池 payload_pool ([16aed72](https://github.com/jjdufu/x-loadgen/commit/16aed721605d746ff7fd6ab89885101499de87d4))

## [0.8.7](https://github.com/jjdufu/x-loadgen/compare/v0.8.6...v0.8.7) (2026-12-10)

### Features

* **log:** 支持小时级日志保留(默认3h)、1h 压缩轮转与环境变量配置 ([781b8ce](https://github.com/jjdufu/x-loadgen/commit/781b8ce24d3fa77f96361fa817e6729b624d0f33))

## [0.8.6](https://github.com/jjdufu/x-loadgen/compare/v0.8.5...v0.8.6) (2026-12-07)

### Performance Improvements

* **report,web:** 根治长跑 loop 场景下 WebUI 报告全表扫描、锁争用与高频重绘卡顿 ([a72843a](https://github.com/jjdufu/x-loadgen/commit/a72843a565655d736b67f41cf382d882304e33ab))

## [0.8.5](https://github.com/jjdufu/x-loadgen/compare/v0.8.4...v0.8.5) (2026-12-06)

### Features

* **log:** 支持进程日志按周期自动切分 gzip 压缩与保留天数配置，并根治报告页多桌面焦点抢夺 ([8cab705](https://github.com/jjdufu/x-loadgen/commit/8cab70527b0173426c3a42b93e2efa04158629e6))

### Bug Fixes

* **engine:** 根治持续压测 JoinSet 内存泄漏、SQLite 锁冲突与热路径开销 ([7f6a727](https://github.com/jjdufu/x-loadgen/commit/7f6a727c2f63a6f237c4d6008df78e8035518df1))
* **web:** 修正设置页日志策略保存按钮的 UiButton variant 类型 ([ee2c0ad](https://github.com/jjdufu/x-loadgen/commit/ee2c0ad46b51f76e3fff9461af2c9399cd123438))

## [0.8.4](https://github.com/jjdufu/x-loadgen/compare/v0.8.3...v0.8.4) (2026-12-04)

### Features

* **engine:** 支持随机加权选路、动态并发/QPS波动仿真、长跑采样熔断与集合幂等同步 ([e15a525](https://github.com/jjdufu/x-loadgen/commit/e15a5252f1e787c63824d17f578cf9453103dd11))

### Bug Fixes

* **web:** 根治弹窗、下拉框与后台页抢夺焦点问题 ([52c808e](https://github.com/jjdufu/x-loadgen/commit/52c808e06af01eef1716235900518ec1b23596e2))

## [0.8.3](https://github.com/jjdufu/x-loadgen/compare/v0.8.2...v0.8.3) (2026-12-04)

### Features

* **report:** 重构高密度产品压测报告、补齐报文与带宽统计并适配 mazbri 视觉风格 ([8994c23](https://github.com/jjdufu/x-loadgen/commit/8994c23f84684f1eac7a7bbf8ae9348633fb05e5))

## [0.8.2](https://github.com/jjdufu/x-loadgen/compare/v0.8.1...v0.8.2) (2026-12-04)

### Features

* **callbacks:** 新增异步回调接收器、HMAC 验签取证、故障注入与压测回调对账报告 ([210bfb8](https://github.com/jjdufu/x-loadgen/commit/210bfb81f01afe2e8935b27f9c86ec4e71fa48a1))

## [0.8.1](https://github.com/jjdufu/x-loadgen/compare/v0.8.0...v0.8.1) (2026-12-03)

### Bug Fixes

* **auth:** 修复改密后浏览器自动保存错位、登录容错首尾空白并补充一键复制 ([74bd556](https://github.com/jjdufu/x-loadgen/commit/74bd556cdcb3f1cbc104cc0882707ed09dfc6b9f))

## [0.8.0](https://github.com/jjdufu/x-loadgen/compare/v0.7.1...v0.8.0) (2026-11-28)

### ⚠ BREAKING CHANGES

* 适配 mazbri v0.7.0 无版本单密钥传输信封并移除请求绑定 ([8cf6ab8](https://github.com/jjdufu/x-loadgen/commit/8cf6ab85a82875c2153f2ddc6f50f14ecf2cc04b))

### Features

* 适配 mazbri v0.7.0 无版本单密钥传输信封并移除请求绑定 ([8cf6ab8](https://github.com/jjdufu/x-loadgen/commit/8cf6ab85a82875c2153f2ddc6f50f14ecf2cc04b))

## [0.7.1](https://github.com/jjdufu/x-loadgen/compare/v0.7.0...v0.7.1) (2026-11-27)

### Bug Fixes

* **web:** 统一亮暗双模式悬停交互令牌、消除按钮悬停微闪与暗色主按钮光渗并精简修改密码表单 ([f08ab8e](https://github.com/jjdufu/x-loadgen/commit/f08ab8e929dd379633dd13c53a36abe177936fac))

## [0.7.0](https://github.com/jjdufu/x-loadgen/compare/v0.6.2...v0.7.0) (2026-11-27)

### ⚠ BREAKING CHANGES

* 完整历史记录含密钥、压测重跑与报告深度拆解对比，库结构升到 v4 不做迁移 ([fb49fa1](https://github.com/jjdufu/x-loadgen/commit/fb49fa1d0763c4a7e9758eb601812f49d7cfa98a))

### Features

* 完整历史记录含密钥、压测重跑与报告深度拆解对比，库结构升到 v4 不做迁移 ([fb49fa1](https://github.com/jjdufu/x-loadgen/commit/fb49fa1d0763c4a7e9758eb601812f49d7cfa98a))

## [0.6.2](https://github.com/jjdufu/x-loadgen/compare/v0.6.1...v0.6.2) (2026-11-26)

### Bug Fixes

* **crypto:** 同步对齐 TransportEnvelope v1 四向子密钥派生、AAD/MAC 域绑定与黄金向量 ([542de0b](https://github.com/jjdufu/x-loadgen/commit/542de0ba9fe4950c322190816044717943469de6))

## [0.6.1](https://github.com/jjdufu/x-loadgen/compare/v0.6.0...v0.6.1) (2026-11-22)

### Bug Fixes

* **deps:** 升级密码学栈、argon2 0.6、getrandom 0.4、reqwest 0.13.5 与 base64 0.23 ([3b2be52](https://github.com/jjdufu/x-loadgen/commit/3b2be5265cc22c0832e1fac481782e0eb529d425))

## [0.6.0](https://github.com/jjdufu/x-loadgen/compare/v0.5.3...v0.6.0) (2026-11-18)

### ⚠ BREAKING CHANGES

* 请求流水号改为 UUIDv7 并主动发送 W3C traceparent，库结构升到 v3 不做迁移 ([bcb179b](https://github.com/jjdufu/x-loadgen/commit/bcb179b09253d733ba990f4ebe57004c05f5ee0c))

### Features

* 失败样本保留 2KB 响应体，报告新增按接口/租户分项、状态码分布与错误 Top N ([f68599c](https://github.com/jjdufu/x-loadgen/commit/f68599cabbeecbd9241eb7111b9b070f65d6285a))
* 单发落库为单发历史，新增 /api/v1/probes 接口与工作台「单发历史」侧栏 ([d08cfd1](https://github.com/jjdufu/x-loadgen/commit/d08cfd10b4c3759314372cd44c1257a583321f91))
* 请求新增 captures 提取变量，取值写入样本与单发结果并可在后续请求中引用 ([8bbe3dc](https://github.com/jjdufu/x-loadgen/commit/8bbe3dc62362a54ef80701ba3cd1aa9eea0fd1b2))
* 请求流水号改为 UUIDv7 并主动发送 W3C traceparent，库结构升到 v3 不做迁移 ([bcb179b](https://github.com/jjdufu/x-loadgen/commit/bcb179b09253d733ba990f4ebe57004c05f5ee0c))

## [0.5.3](https://github.com/jjdufu/x-loadgen/compare/v0.5.2...v0.5.3) (2026-11-16)

### Bug Fixes

* mazbri 信封 AEAD AAD 恢复为仅 tenant_id，与网关一致 ([94b3776](https://github.com/jjdufu/x-loadgen/commit/94b3776f424fb68f24a87ff193890882f5eae147))

## [0.5.2](https://github.com/jjdufu/x-loadgen/compare/v0.5.1...v0.5.2) (2026-11-16)

### Features

* **ci:** 将前端构建与 CI 升级到 Node 26 LTS ([f5cbdbd](https://github.com/jjdufu/x-loadgen/commit/f5cbdbdeb97c76223fe89ede59e2c93619d7c302))

## [0.5.1](https://github.com/jjdufu/x-loadgen/compare/v0.5.0...v0.5.1) (2026-11-16)

### Features

* **docs:** 新增免 WebUI curl 调用手册并补全 OpenAPI 与鉴权说明 ([21316c9](https://github.com/jjdufu/x-loadgen/commit/21316c922fd2453584e6ed1720c634e4b0eab7b1))

### Bug Fixes

* **web:** 阻止 Dialog/Select 等默认抢焦点并补齐失焦与钥匙串防护 ([902e990](https://github.com/jjdufu/x-loadgen/commit/902e99047ffd42f5742184fc5a229bab2b992bfb))

## [0.5.0](https://github.com/jjdufu/x-loadgen/compare/v0.4.2...v0.5.0) (2026-11-14)

### ⚠ BREAKING CHANGES

* 全面加固压测引擎精度、密码学信封绑定、会话安全、数据库事务与前端体验 ([f0c36a0](https://github.com/jjdufu/x-loadgen/commit/f0c36a0e9cc3a01fbd1f6c92a0a9267462985066))

### Features

* 全面加固压测引擎精度、密码学信封绑定、会话安全、数据库事务与前端体验 ([f0c36a0](https://github.com/jjdufu/x-loadgen/commit/f0c36a0e9cc3a01fbd1f6c92a0a9267462985066))

## [0.4.2](https://github.com/jjdufu/x-loadgen/compare/v0.4.1...v0.4.2) (2026-11-13)

### Bug Fixes

* **web:** 修复工作台分栏与主题下拉、文档/设置对齐及后台焦点抢占问题 ([42ef6bf](https://github.com/jjdufu/x-loadgen/commit/42ef6bfaba2607a930523833991fe3d7124beb8f))

## [0.4.1](https://github.com/jjdufu/x-loadgen/compare/v0.4.0...v0.4.1) (2026-11-12)

### Features

* **settings,runs:** 新增系统快捷键管理中心并为压测任务与负载预设接入共用搜索框 ([34d0ed7](https://github.com/jjdufu/x-loadgen/commit/34d0ed7a489612c9b38a1a0cd347baa3ec58864c))
* **workspace:** 收敛单新建请求按钮、默认隐藏响应栏并补齐集合重命名与纯中文文案 ([afd28fd](https://github.com/jjdufu/x-loadgen/commit/afd28fd910901172d2292bd4eac230d641725bf8))
* **shell:** 精简顶栏与侧栏导航并统一路由标题及紧凑页脚动态状态 ([4a58d63](https://github.com/jjdufu/x-loadgen/commit/4a58d63ff919feb64a7339ad6a76d9c053204cea))

### Bug Fixes

* **report,openapi:** 修复离线报告时间戳与卡片布局并汉化内置接口文档与发版同步 ([acac81c](https://github.com/jjdufu/x-loadgen/commit/acac81c5cd11076fc1e958ece2487b71ea6344b4))
* **ui:** 修复纯黑模式原生表单色差并封装共用搜索框与确认弹窗组件 ([47c7e97](https://github.com/jjdufu/x-loadgen/commit/47c7e97b0ff807d660dc9ced2a44ec81cc25620f))

## [0.4.0](https://github.com/jjdufu/x-loadgen/compare/v0.3.0...v0.4.0) (2026-11-12)

### ⚠ BREAKING CHANGES

* **web:** 重构为 Shadcn/ui × Vercel Geist 新瑞士极简风并内置可视化接口文档 ([daa5654](https://github.com/jjdufu/x-loadgen/commit/daa5654e0cf9c8b2fce54c407c955708daaeb48d))

### Features

* **web:** 重构为 Shadcn/ui × Vercel Geist 新瑞士极简风并内置可视化接口文档 ([daa5654](https://github.com/jjdufu/x-loadgen/commit/daa5654e0cf9c8b2fce54c407c955708daaeb48d))

## [0.3.0](https://github.com/jjdufu/x-loadgen/compare/v0.2.0...v0.3.0) (2026-11-12)

### ⚠ BREAKING CHANGES

* 重构为 Hoppscotch 风格双协议接口调试与高并发压测工作台 ([6d5fc5e](https://github.com/jjdufu/x-loadgen/commit/6d5fc5ef61dcf3eddc26db97e0006ddceeee594f))

### Features

* 重构为 Hoppscotch 风格双协议接口调试与高并发压测工作台 ([6d5fc5e](https://github.com/jjdufu/x-loadgen/commit/6d5fc5ef61dcf3eddc26db97e0006ddceeee594f))

## [0.2.0](https://github.com/jjdufu/x-loadgen/compare/v0.1.0...v0.2.0) (2026-11-12)

### ⚠ BREAKING CHANGES

* 登录口令即长期令牌，移除会话机制 ([6e9219d](https://github.com/jjdufu/x-loadgen/commit/6e9219dca704a035dd16d20d98ba16db5130375b))

### Features

* 完善自动化 API（模板启动、断言判定、OpenAPI） ([f94c73e](https://github.com/jjdufu/x-loadgen/commit/f94c73e57ea252dc0e8f668a3403a71068466d40))
* 登录口令即长期令牌，移除会话机制 ([6e9219d](https://github.com/jjdufu/x-loadgen/commit/6e9219dca704a035dd16d20d98ba16db5130375b))

## 0.1.0 (2026-11-11)

首次发布。
