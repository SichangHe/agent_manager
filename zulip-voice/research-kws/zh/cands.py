CANDS = {
 "start":  ["开始口述", "注意注意", "小智小智", "启动录入", "听我口令"],
 "command":["指令模式", "下达指令", "指挥官", "土豆", "土豆土豆"],
 "end":    ["发送完毕", "说完发送", "番茄", "发射出去", "番茄番茄"],
 "cancel": ["龙卷风", "取消作废", "全部作废", "撤销重来", "作废重来"],
}
ALL = [w for ws in CANDS.values() for w in ws]
ROLE = {w: r for r, ws in CANDS.items() for w in ws}
