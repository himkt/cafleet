package screen

import (
	"bytes"
	"unicode/utf8"
)

type parserState uint8

const (
	ground parserState = iota
	escape
	csi
	osc
	dcsHeader
	dcsBody
	ignoredString
)

type parameter struct {
	start, end int
}

type parser struct {
	state              parserState
	utf8               [utf8.UTFMax]byte
	utf8Len            int
	prefix             [2]byte
	prefixLen          int
	intermediate       bool
	paramSeen          bool
	discard            bool
	params             [32]parameter
	values             [32]int
	paramLen, valueLen int
	paramStart, number int
	paramOverflow      bool
	oscCommand         byte
	oscTitle, oscSkip  bool
	oscBytes           []byte
}

func (p *parser) start(state parserState) {
	p.state = state
	p.prefixLen, p.paramLen, p.valueLen, p.paramStart, p.number = 0, 0, 0, 0, 0
	p.intermediate, p.paramSeen, p.discard, p.paramOverflow = false, false, false, false
}

func (p *parser) advance(m *Model, b byte) {
	if p.state == ground && p.utf8Len != 0 {
		p.utf8[p.utf8Len] = b
		p.utf8Len++
		if !utf8.FullRune(p.utf8[:p.utf8Len]) {
			return
		}
		r, size := utf8.DecodeRune(p.utf8[:p.utf8Len])
		if r != utf8.RuneError || size > 1 {
			p.utf8Len = 0
			m.print(r)
			return
		}
		p.utf8Len = 0
	}
	if p.state == osc {
		p.oscByte(m, b)
		return
	}
	switch b {
	case 0x18, 0x1a:
		p.state = ground
		return
	case 0x1b:
		p.start(escape)
		return
	}
	switch p.state {
	case ground:
		if isASCIIControl(b) {
			m.control(b)
		} else if b < utf8.RuneSelf {
			m.print(rune(b))
		} else if b >= 0xc2 && b <= 0xf4 {
			p.utf8[0], p.utf8Len = b, 1
		}
	case escape:
		p.escapeByte(m, b)
	case csi, dcsHeader:
		p.sequenceByte(m, b)
	case dcsBody:
		if b == 0x9c {
			p.state = ground
		}
	}
}

func (p *parser) escapeByte(m *Model, b byte) {
	switch {
	case b < 0x20:
		m.control(b)
	case b <= 0x2f:
		p.intermediate = true
	case b <= 0x7e:
		p.state = ground
		if p.intermediate {
			return
		}
		switch b {
		case '[':
			p.start(csi)
		case ']':
			p.oscCommand, p.oscTitle, p.oscSkip = 0, false, m.title == nil
			p.state = osc
		case 'P':
			p.start(dcsHeader)
		case 'X', '^', '_':
			p.state = ignoredString
		case '7':
			m.saveCursor()
		case '8':
			m.restoreCursor()
		case 'M':
			m.active().moveRow(-1, true)
		case 'c':
			m.reset()
		}
	}
}

func (p *parser) sequenceByte(m *Model, b byte) {
	switch {
	case b < 0x20:
		if p.state == csi {
			m.control(b)
		}
	case b < 0x30:
		p.intermediate = true
		p.addPrefix(b)
	case b < 0x40:
		if p.intermediate || b >= '<' && p.paramSeen {
			p.discard = true
			return
		}
		p.paramSeen = true
		switch b {
		case ':', ';':
			p.addValue(b == ';')
		case '<', '=', '>', '?':
			p.addPrefix(b)
		default:
			p.number = min(65535, p.number*10+int(b-'0'))
		}
	case b <= 0x7e:
		if p.state == dcsHeader {
			if p.discard {
				p.state = ignoredString
			} else {
				p.state = dcsBody
			}
			return
		}
		p.state = ground
		if !p.discard {
			p.addValue(true)
			m.dispatchCSI(p, b)
		}
	}
}

func (p *parser) addPrefix(b byte) {
	if p.prefixLen < len(p.prefix) {
		p.prefix[p.prefixLen] = b
		p.prefixLen++
	} else {
		p.paramOverflow = true
	}
}

func (p *parser) addValue(end bool) {
	if p.valueLen == len(p.values) {
		p.paramOverflow = true
		return
	}
	p.values[p.valueLen] = p.number
	p.valueLen++
	p.number = 0
	if end {
		p.params[p.paramLen] = parameter{p.paramStart, p.valueLen}
		p.paramLen++
		p.paramStart = p.valueLen
	}
}

func (p *parser) param(index int) []int {
	part := p.params[index]
	return p.values[part.start:part.end]
}

func (p *parser) value(index, fallback int) int {
	if index < p.paramLen {
		if value := p.param(index)[0]; value != 0 {
			return value
		}
	}
	return fallback
}

func (p *parser) oscByte(m *Model, b byte) {
	switch b {
	case 0x07, 0x18, 0x1a, 0x1b:
		p.start(ground)
		if b == 0x1b {
			p.state = escape
		}
		if p.oscTitle && !p.oscSkip {
			m.title(bytes.Clone(p.oscBytes))
		}
		p.oscBytes = nil
	default:
		if b < 0x20 || p.oscSkip {
			return
		}
		p.collectTitle(b)
	}
}

func (p *parser) collectTitle(b byte) {
	switch {
	case p.oscTitle && b != ';':
		p.oscBytes = append(p.oscBytes, b)
	case p.oscTitle:
		p.oscSkip = true
		p.oscBytes = nil
	case p.oscCommand == 0 && (b == '0' || b == '2'):
		p.oscCommand = b
	case p.oscCommand != 0 && b == ';':
		p.oscTitle = true
	default:
		p.oscSkip = true
	}
}
