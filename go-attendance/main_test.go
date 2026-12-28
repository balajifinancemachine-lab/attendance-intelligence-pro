package main

import "testing"

func TestIsValidMonth(t *testing.T) {
	if !isValidMonth("2026-12") {
		t.Fatal("expected valid month")
	}
	if isValidMonth("2026-13") || isValidMonth("bad") {
		t.Fatal("expected invalid month rejected")
	}
}
