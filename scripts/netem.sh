#!/usr/bin/env bash
# Нестабільна мережа до реєстратора для перевірки (Фаза 12.7, лише Linux, потрібен sudo):
# затримка, розкид і втрата пакетів на вихідному трафіку до одного вузла; решта мережі
# не зачіпається.
#
#   sudo scripts/netem.sh on  <інтерфейс> <IP реєстратора> [затримка] [розкид] [втрати]
#   sudo scripts/netem.sh off <інтерфейс>
#   scripts/netem.sh show <інтерфейс>
#
# Типово: затримка 200ms, розкид 100ms, втрати 5%. Приклад:
#   sudo scripts/netem.sh on enp3s0 192.168.3.54 300ms 150ms 10%
# Інтерфейс — з `ip route get <IP>` (слово після «dev»). Втрачаються й підтвердження
# TCP, тож відео від реєстратора теж іде з перебоями. Обрив — втрати 100%.
# Не забудьте `off`: налаштування живе до перезавантаження.
set -euo pipefail

usage() { sed -n '2,15p' "$0" | sed 's/^# \{0,1\}//'; exit 1; }
[ "$#" -ge 2 ] || usage
cmd=$1 dev=$2

case "$cmd" in
  on)
    [ "$#" -ge 3 ] || usage
    host=$3 delay=${4:-200ms} jitter=${5:-100ms} loss=${6:-5%}
    tc qdisc del dev "$dev" root 2>/dev/null || true
    tc qdisc add dev "$dev" root handle 1: prio
    tc qdisc add dev "$dev" parent 1:3 handle 30: netem delay "$delay" "$jitter" loss "$loss"
    tc filter add dev "$dev" protocol ip parent 1:0 prio 3 u32 match ip dst "$host/32" flowid 1:3
    echo "увімкнено: $dev → $host, затримка $delay ±$jitter, втрати $loss"
    ;;
  off)
    tc qdisc del dev "$dev" root 2>/dev/null || true
    echo "вимкнено: $dev"
    ;;
  show)
    tc qdisc show dev "$dev"
    tc filter show dev "$dev"
    ;;
  *) usage ;;
esac
