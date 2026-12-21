#!/usr/bin/env bash
# Звіт довгого тесту (Фаза 12.7): рядки «стан: …» з журналу HikView у таблицю і зміна
# пам'яті, дескрипторів і потоків від першого рядка до останнього.
#
#   scripts/soak-report.sh [журнал...]
#
# Без аргументів — hikview.log і ротовані hikview.N.log з теки журналу ОС, від
# найстарішого. Рядок стану з'являється раз на 10 хв (HIKVIEW_STATS=секунди — частіше).
set -euo pipefail

if [ "$#" -eq 0 ]; then
  case "$(uname -s)" in
    Darwin) dir="$HOME/Library/Logs/HikView" ;;
    *) dir="${XDG_STATE_HOME:-$HOME/.local/state}/hikview" ;;
  esac
  files=()
  for n in 4 3 2 1; do
    [ -f "$dir/hikview.$n.log" ] && files+=("$dir/hikview.$n.log")
  done
  [ -f "$dir/hikview.log" ] && files+=("$dir/hikview.log")
  if [ "${#files[@]}" -eq 0 ]; then
    echo "журналу немає в $dir" >&2
    exit 1
  fi
  set -- "${files[@]}"
fi

# Новий запуск застосунку (рядок версії) починає новий сеанс у звіті.
cat "$@" | awk '
  / INFO HikView [0-9]/ { session++; print ""; print "== Запуск " session ": " substr($0, 1, 19); first = "" }
  /стан: пам.ять/ {
    # Журнал почався посеред запуску (найстаріший файл із рядком версії вже видалено).
    if (session == 0) { session = 1; print "== Запуск 1: початок у журналі не збережено"; first = "" }
    t = substr($0, 1, 19)
    line = $0
    sub(/.*стан: /, "", line)
    n = split(line, p, /, /)
    # пам.ять N МБ | дескрипторів N | потоків N | камер працює R з T | перепідключень N | кадрів N
    split(p[1], a, " "); mem = a[2]
    split(p[2], a, " "); fds = a[2]
    split(p[3], a, " "); thr = a[2]
    split(p[4], a, " "); cams = a[3] "/" a[5]
    split(p[5], a, " "); rec = a[2]
    split(p[6], a, " "); fr = a[2]
    if (first == "") {
      printf "%-19s %8s %8s %8s %8s %14s %14s\n", "час", "МБ", "дескр.", "потоки", "камери", "перепідкл.", "кадри"
      first = 1; m0 = mem; f0 = fds; t0 = thr; s0 = t
    }
    printf "%-19s %8s %8s %8s %8s %14s %14s\n", t, mem, fds, thr, cams, rec, fr
    m1 = mem; f1 = fds; t1 = thr; s1 = t; have[session] = 1
    last_m0[session] = m0; last_m1[session] = m1; last_f0[session] = f0; last_f1[session] = f1
    last_t0[session] = t0; last_t1[session] = t1; from[session] = s0; to[session] = s1
  }
  END {
    for (s = 1; s <= session; s++) if (have[s]) {
      printf "\nЗапуск %d, %s … %s: пам'"'"'ять %s → %s МБ, дескрипторів %s → %s, потоків %s → %s\n",
        s, from[s], to[s], last_m0[s], last_m1[s], last_f0[s], last_f1[s], last_t0[s], last_t1[s]
    }
    any = 0
    for (s in have) any = 1
    if (!any) print "рядків стану немає"
  }'
