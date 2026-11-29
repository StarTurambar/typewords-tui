#!/usr/bin/env bash
# 发版前校验 CHANGELOG.md 的 [Unreleased] 小节已清空，并区分「小节不存在」与「已清空」。
#
# 发布 workflow（.github/workflows/release.yml）的 guard 作业调用它；本地也可以直接跑：
#   bash scripts/check-unreleased.sh
#
# 为什么单独一个脚本：guard 需要把 scripts/changelog.sh 的 1（小节为空）/ 3（小节不存在）
# 映射成「可以发版」与「拦住发版」，而 YAML 里的分支没法被测试覆盖——光靠 grep workflow
# 文本，把「缺小节」的分支删掉也照样绿。脚本化之后 tests/changelog_script.rs 直接跑它，
# 两种输入的判定都被真实执行。
#
# 用法：bash scripts/check-unreleased.sh [--file FILE]
#   --file FILE 变更日志路径，默认是仓库根的 CHANGELOG.md
#
# 退出码：0 已清空（可以发版）；1 还有未归档条目；2 缺少 [Unreleased] 小节；
#         3 读取或解析变更日志失败；4 参数错误。
set -euo pipefail

script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
file="$script_dir/../CHANGELOG.md"

usage() {
  cat >&2 <<'USAGE'
用法：bash scripts/check-unreleased.sh [--file FILE]

校验 CHANGELOG.md 的 [Unreleased] 小节已清空（发布 workflow 的 guard 用它）。
  --file FILE 变更日志路径，默认是仓库根的 CHANGELOG.md

退出码：0 已清空；1 还有未归档条目；2 缺少 [Unreleased] 小节；3 读取或解析失败；4 参数错误。
USAGE
}

while [ $# -gt 0 ]; do
  case "$1" in
    --file)
      [ $# -ge 2 ] || { usage; exit 4; }
      file="$2"
      shift 2
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      printf '未知参数：%s\n' "$1" >&2
      usage
      exit 4
      ;;
  esac
done

status=0
body=$(bash "$script_dir/changelog.sh" unreleased --file "$file") || status=$?

case "$status" in
  0)
    printf 'CHANGELOG.md 的 [Unreleased] 下还有未归档条目，发版前应整段移到该版本的「## [x.y.z] - 日期」下：\n' >&2
    printf '%s\n' "$body" >&2
    exit 1
    ;;
  1)
    echo "CHANGELOG.md 的 [Unreleased] 已清空"
    exit 0
    ;;
  3)
    printf 'CHANGELOG.md 缺少「## [Unreleased]」小节：发版提交也要保留它，新改动先记在这里\n' >&2
    exit 2
    ;;
  *)
    printf '读取 [Unreleased] 小节失败（scripts/changelog.sh 退出码 %s）\n' "$status" >&2
    exit 3
    ;;
esac
