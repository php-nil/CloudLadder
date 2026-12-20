"""SMB 网关（gateways/smb，原 smb-oracle）：SMB2 → cld-server 公开 HTTP 契约的翻译层。

独立于 server/ 的可选接入组件（已冻结为测试 oracle；产品化接入见服务端内嵌网关
server/src/smb/）：客户端无需安装额外软件，直接用系统 SMB（资源管理器 / Office /
net use）访问；网关把 Windows 风格的 SMB2 请求逐条翻译成服务端已公开的
WebDAV/HTTP 调用，不引用服务端内部实现。业务语义（权限、回收站、版本等）仍只在
server 裁决；当前翻译不了的语义记成 gap 证据（见 docs/smb-gap-matrix.md）。
"""

__version__ = "0.1.0"
