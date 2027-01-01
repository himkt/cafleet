package main

import "github.com/himkt/cafleet"

const approvedMajor, approvedMinor, approvedPatch = 0, 48, 0

var _ [versionMajor - approvedMajor]struct{}
var _ [approvedMajor - versionMajor]struct{}
var _ [versionMinor - approvedMinor]struct{}
var _ [approvedMinor - versionMinor]struct{}
var _ [versionPatch - approvedPatch]struct{}
var _ [approvedPatch - versionPatch]struct{}

var _ [versionMajor - cafleet.VersionMajor]struct{}
var _ [cafleet.VersionMajor - versionMajor]struct{}
var _ [versionMinor - cafleet.VersionMinor]struct{}
var _ [cafleet.VersionMinor - versionMinor]struct{}
var _ [versionPatch - cafleet.VersionPatch]struct{}
var _ [cafleet.VersionPatch - versionPatch]struct{}
