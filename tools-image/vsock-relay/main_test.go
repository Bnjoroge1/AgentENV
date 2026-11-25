package main

import (
	"strings"
	"testing"
)

func TestParseServes(t *testing.T) {
	specs, err := parseServes([]string{
		"5004:127.0.0.1:22",
		"49983:127.0.0.1:49983",
	})
	if err != nil {
		t.Fatalf("parseServes: %v", err)
	}
	if len(specs) != 2 {
		t.Fatalf("got %d specs", len(specs))
	}
	if specs[0].vsockPort != 5004 || specs[0].target != "127.0.0.1:22" {
		t.Fatalf("unexpected first spec: %+v", specs[0])
	}

	for _, invalid := range []string{
		"",
		"5004",
		"5004:",
		"0:127.0.0.1:22",
		"1073741824:127.0.0.1:22",
		"abc:127.0.0.1:22",
		"5004:not-a-host",
	} {
		if _, err := parseServes([]string{invalid}); err == nil {
			t.Errorf("parseServes(%q) accepted an invalid mapping", invalid)
		}
	}
}

func TestParsePublishes(t *testing.T) {
	specs, err := parsePublishes([]string{
		"/run/aenv/host/git.sock=5000",
		"/run/aenv/host/cache.sock=5001",
		"/run/aenv/host/services.sock=5003",
	})
	if err != nil {
		t.Fatalf("parsePublishes: %v", err)
	}
	if len(specs) != 3 || specs[0].path != "/run/aenv/host/git.sock" || specs[0].port != 5000 {
		t.Fatalf("unexpected specs: %+v", specs)
	}

	for _, invalid := range []string{
		"",
		"4000",
		"/run/aenv/host/git.sock",
		"relative/git.sock=5000",
		"/run/aenv/host/git.sock=",
		"/run/aenv/host/git.sock=0",
		"/run/aenv/host/git.sock=1073741824",
	} {
		if _, err := parsePublishes([]string{invalid}); err == nil {
			t.Errorf("parsePublishes(%q) accepted an invalid mapping", invalid)
		}
	}
}

func TestParsePublishesRejectsDuplicatePaths(t *testing.T) {
	for _, mappings := range [][]string{
		{
			"/run/aenv/host/git.sock=5000",
			"/run/aenv/host/git.sock=5001",
		},
		{
			"/run/aenv/host/git.sock=5000",
			"/run/aenv/host/./git.sock=5001",
		},
		{
			"/run/aenv/host/git.sock=5000",
			"/run/aenv//host/git.sock=5001",
		},
	} {
		specs, err := parsePublishes(mappings)
		if err == nil {
			t.Fatalf("parsePublishes(%q) accepted duplicate paths: %+v", mappings, specs)
		}
		if !strings.Contains(err.Error(), "duplicate Unix socket path") {
			t.Fatalf("parsePublishes(%q) error does not name the duplicate: %v", mappings, err)
		}
	}

	specs, err := parsePublishes([]string{
		"/run/aenv/host/git.sock=5000",
		"/run/aenv/host/cache.sock=5001",
	})
	if err != nil {
		t.Fatalf("parsePublishes with distinct paths: %v", err)
	}
	if len(specs) != 2 {
		t.Fatalf("got %d specs", len(specs))
	}
}

func TestSplitBudgets(t *testing.T) {
	cases := []struct {
		name                   string
		maxConns, serveMax     int
		serves, publishes      bool
		wantInbound, wantOutbd int
	}{
		{"both directions", 768, 192, true, true, 192, 576},
		{"serve only keeps the whole budget", 768, 192, true, false, 768, 0},
		{"publish only keeps the whole budget", 100, 192, false, true, 0, 100},
	}
	for _, test := range cases {
		inbound, outbound := splitBudgets(test.maxConns, test.serveMax, test.serves, test.publishes)
		if inbound != test.wantInbound || outbound != test.wantOutbd {
			t.Errorf("%s: splitBudgets = (%d, %d), want (%d, %d)",
				test.name, inbound, outbound, test.wantInbound, test.wantOutbd)
		}
		if inbound+outbound != test.maxConns {
			t.Errorf("%s: budgets sum to %d, want the %d-connection device budget",
				test.name, inbound+outbound, test.maxConns)
		}
	}
}

func TestParsePort(t *testing.T) {
	for input, want := range map[string]uint32{"1": 1, "5000": 5000, "1073741823": 1073741823} {
		got, err := parsePort(input)
		if err != nil {
			t.Errorf("parsePort(%q): %v", input, err)
			continue
		}
		if got != want {
			t.Errorf("parsePort(%q) = %d, want %d", input, got, want)
		}
	}
	for _, input := range []string{"0", "1073741824", "-1", "65536x", ""} {
		if _, err := parsePort(input); err == nil {
			t.Errorf("parsePort(%q) accepted an invalid port", input)
		}
	}
}
