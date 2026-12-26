# Counts words and adds numbers up, as reports do.
{
	for (i = 1; i <= NF; i++) seen[$i]++
	letters += length($0)
	sum += NR * 0.5
	if ($1 ~ /^[a-m].*[aeiou]$/) matched++
}
END {
	for (word in seen) if (seen[word] > most) most = seen[word]
	print NR, letters, sum, matched, most
}
