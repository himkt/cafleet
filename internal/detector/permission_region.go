package detector

import "strings"

type PermissionRegion struct {
	bounds   regionBounds
	rule     string
	geometry permissionRegionGeometry
	rows     []string
}

type permissionRegionGeometry struct {
	rows, columns, paintedColumns uint16
	alternate, alternateKnown     bool
}

func permissionGeometry(view View) permissionRegionGeometry {
	return permissionRegionGeometry{
		rows: view.Screen.Rows, columns: view.Screen.Cols, paintedColumns: view.PaintedCols,
		alternate: view.Screen.AlternateScreen, alternateKnown: view.AlternateScreenKnown,
	}
}

func capturePermissionRegion(view View, bounds regionBounds, rule string) *PermissionRegion {
	rows := make([]string, 0, bounds.bottom-bounds.top)
	for _, cells := range view.Screen.Cells[bounds.top:bounds.bottom] {
		rows = append(rows, paintedText(cells))
	}
	return &PermissionRegion{bounds: bounds, rule: rule, geometry: permissionGeometry(view), rows: rows}
}

func (region *PermissionRegion) SameGeometry(other *PermissionRegion) bool {
	return region != nil && other != nil && region.geometry == other.geometry
}

func (region *PermissionRegion) MatchesTransit(view View) bool {
	if region == nil || !view.CursorKnown || permissionGeometry(view) != region.geometry ||
		int(region.bounds.bottom) > len(view.Screen.Cells) {
		return false
	}
	for i, previous := range region.rows {
		cells := view.Screen.Cells[int(region.bounds.top)+i]
		if len(cells) != int(region.geometry.columns) {
			return false
		}
		current := paintedText(cells)
		if current != previous && !autoCheckNoMarkerErased(region.rule, previous, current) {
			return false
		}
	}
	return true
}

func autoCheckNoMarkerErased(rule, previous, current string) bool {
	if rule != claudeAutoCheckRule || strings.TrimRight(previous, " \t\n\r\v\f") != " ❯ No" {
		return false
	}
	before, _ := strings.CutPrefix(previous, " ❯ ")
	after, ok := strings.CutPrefix(current, "   ")
	return ok && before == after
}
