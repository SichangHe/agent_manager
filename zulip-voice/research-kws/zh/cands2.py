CANDS = {
 "start":  ["开始听写", "注意听令", "听我号令", "启动口令", "开始口令"],
 "command":["发布指令", "指挥中心"],
 "end":    ["发射信号", "发射完毕"],
 "cancel": ["全部撤销", "整个作废"],
}
ALL = [w for ws in CANDS.values() for w in ws]
ROLE = {w: r for r, ws in CANDS.items() for w in ws}
