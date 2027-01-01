package screen

type Snapshot struct {
	Rows, Cols                                  uint16
	CursorRow, CursorCol                        uint16
	AlternateScreen, BracketedPaste, HideCursor bool
	SynchronizedOutput                          bool
	Contents                                    string
	Wrapped                                     []bool
	Cells                                       [][]Cell
}

type Cell struct {
	Contents                              string
	Wide, WideContinuation                bool
	Foreground, Background                Color
	Bold, Dim, Italic, Underline, Inverse bool
}

type Color struct {
	Kind           ColorKind
	Index, R, G, B uint8
}

type ColorKind uint8

const (
	ColorDefault ColorKind = iota
	ColorIndexed
	ColorRGB
)
