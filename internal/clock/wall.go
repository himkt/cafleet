package clock

import (
	"errors"
	"regexp"
	"time"
)

var (
	wallTimestamp     = regexp.MustCompile(`\A([0-9]{4}-[0-9]{2}-[0-9]{2})[Tt ]([0-9]{2}:[0-9]{2}:)([0-9]{2})(\.[0-9]+)?(?:[Zz]|([+−-])([01][0-9]|2[0-3]):([0-5][0-9]))\z`)
	errInvalidRFC3339 = errors.New("invalid RFC3339 timestamp")
)

func ParseRFC3339(value string) (time.Time, error) {
	parts := wallTimestamp.FindStringSubmatch(value)
	if parts == nil {
		return time.Time{}, errInvalidRFC3339
	}
	date, hourMinute, second, fraction := parts[1], parts[2], parts[3], parts[4]
	if second == "60" {
		second = "59"
	}
	local, err := time.Parse("2006-01-02T15:04:05", date+"T"+hourMinute+second+fraction[:min(len(fraction), 10)])
	if err != nil {
		return time.Time{}, errInvalidRFC3339
	}
	sign, hours, minutes := parts[5], parts[6], parts[7]
	if sign == "" {
		return local, nil
	}
	offset := decimalPair(hours)*3600 + decimalPair(minutes)*60
	if offset == 0 {
		return local, nil
	}
	if sign != "+" {
		offset = -offset
	}
	return local.Add(-time.Duration(offset) * time.Second).In(time.FixedZone("", offset)), nil
}

func decimalPair(value string) int {
	return int(value[0]-'0')*10 + int(value[1]-'0')
}
