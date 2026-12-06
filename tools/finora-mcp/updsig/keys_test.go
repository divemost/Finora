package updsig

import (
	"os"
	"testing"
)

// The built-in keys are what keys.txt says. A release has exactly two, with different ids, and never the TEST-ONLY key.
func TestBuiltInKeys(t *testing.T) {
	keys, err := TrustedKeys()
	if err != nil {
		t.Fatalf("keys.txt: %v", err)
	}
	test := testKey(t).Public()
	for _, k := range keys {
		if k.ID == test.ID || k.Pub.Equal(test.Pub) {
			t.Fatal("the TEST-ONLY key is in keys.txt")
		}
	}
	if len(keys) != 0 && len(keys) != 2 {
		t.Fatalf("keys.txt has %d keys, want the primary and the backup", len(keys))
	}
	if len(keys) == 2 && keys[0].ID == keys[1].ID {
		t.Fatal("the two keys have the same id")
	}
}

// A distribution build (FINORA_DIST set) must not be made without the two keys: every update check would fail.
func TestADistributionBuildNeedsBothKeys(t *testing.T) {
	if os.Getenv("FINORA_DIST") == "" {
		t.Skip("FINORA_DIST is not set")
	}
	if keys, err := TrustedKeys(); err != nil || len(keys) != 2 {
		t.Fatalf("keys.txt must hold exactly 2 valid keys for a distribution build: %d keys, %v", len(keys), err)
	}
}
