i=0
s=0
while [ $i -lt 300 ]; do
  i=$((i + 1))
  case $i in *7*) s=$((s + i)) ;; esac
done
echo $s
double() {
  local a=$1
  [ $a -le 1 ] && { echo 1; return; }
  echo $((a * 2))
}
double 1
double 21
x="hello world"
echo ${x%% *} ${x#* } ${#x}
for w in c a b; do printf '%s-%03d\n' $w ${#w}; done
while read -r first rest; do echo "$rest $first"; done < src/words
trap 'echo bye' EXIT
[ -r src/words ] && [ ! -d src/words ] && echo readable
exit 3
