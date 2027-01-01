package mux

import (
	"encoding/json/jsontext"
	json "encoding/json/v2"
	"errors"
	"fmt"
	"strconv"
	"strings"
	"unicode/utf8"
)

type PressKeys struct {
	keys []pressKey
}

type pressKey struct {
	canonical, tmux, herdr string
}

var namedPressKeys = map[string]pressKey{
	"space":     {"Space", "Space", "space"},
	"escape":    {"Escape", "Escape", "esc"},
	"enter":     {"Enter", "Enter", "enter"},
	"tab":       {"Tab", "Tab", "tab"},
	"backspace": {"Backspace", "BSpace", "backspace"},
	"up":        {"Up", "Up", "up"},
	"down":      {"Down", "Down", "down"},
	"left":      {"Left", "Left", "left"},
	"right":     {"Right", "Right", "right"},
	"shift+tab": {"Shift+Tab", "BTab", "shift+tab"},
}

func ParsePressKeys(tokens []string) (PressKeys, error) {
	if len(tokens) < 1 || len(tokens) > 64 {
		return PressKeys{}, errors.New("press requires between 1 and 64 keys")
	}
	keys := make([]pressKey, 0, len(tokens))
	for index, token := range tokens {
		if len(token) > 32 {
			return PressKeys{}, fmt.Errorf("press key at position %d exceeds 32 UTF-8 bytes", index+1)
		}
		key, ok := parsePressKey(token)
		if !ok {
			quoted, err := json.Marshal(token, jsontext.AllowInvalidUTF8(true))
			if err != nil {
				return PressKeys{}, err
			}
			return PressKeys{}, fmt.Errorf("invalid press key at position %d: %s", index+1, quoted)
		}
		keys = append(keys, key)
	}
	return PressKeys{keys: keys}, nil
}

func parsePressKey(token string) (pressKey, bool) {
	if len(token) == 1 && token[0] >= '!' && token[0] <= '~' {
		herdrKey := token
		switch token {
		case "+":
			herdrKey = "plus"
		case "-":
			herdrKey = "minus"
		case ";":
			herdrKey = "semicolon"
		}
		return pressKey{token, fmt.Sprintf("0x%02x", token[0]), herdrKey}, true
	}
	if strings.IndexFunc(token, func(r rune) bool { return r >= utf8.RuneSelf }) >= 0 {
		return pressKey{}, false
	}
	lower := strings.ToLower(token)
	if key, ok := namedPressKeys[lower]; ok {
		return key, true
	}
	if remainder, ok := strings.CutPrefix(lower, "ctrl+"); ok && len(remainder) == 1 && remainder[0] >= 'a' && remainder[0] <= 'z' {
		return pressKey{"Ctrl+" + remainder, "C-" + remainder, lower}, true
	}
	if remainder, ok := strings.CutPrefix(lower, "f"); ok {
		number, err := strconv.Atoi(remainder)
		if err == nil && number >= 1 && number <= 12 && remainder == strconv.Itoa(number) {
			return pressKey{"F" + remainder, "F" + remainder, lower}, true
		}
	}
	return pressKey{}, false
}

func (keys PressKeys) Canonical() []string {
	args := make([]string, 0, len(keys.keys))
	for _, key := range keys.keys {
		args = append(args, key.canonical)
	}
	return args
}

func (keys PressKeys) TmuxArguments() []string {
	args := make([]string, 0, len(keys.keys))
	for _, key := range keys.keys {
		args = append(args, key.tmux)
	}
	return args
}

func (keys PressKeys) HerdrArguments() []string {
	args := make([]string, 0, len(keys.keys))
	for _, key := range keys.keys {
		args = append(args, key.herdr)
	}
	return args
}
