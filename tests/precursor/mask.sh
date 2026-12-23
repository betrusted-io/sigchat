#!/usr/bin/env bash
# usage: <command> | mask.sh
# Hides the PIN, key echoes, numbers, identifiers, link URIs, addresses and Wi-Fi names.
# Reads the PIN from PIN_FILE; without one it prints nothing and exits 2.
# PIN_FILE=/dev/null says there is no PIN to hide.
set -uo pipefail
[ -n "${PIN_FILE:-}" ] || { echo "mask: PIN_FILE is not set" >&2; exit 2; }
export PIN_FILE
exec perl -e '
use strict; use warnings;
my $pin = "";
if ($ENV{PIN_FILE} ne "/dev/null") {
    open(my $f, "<", $ENV{PIN_FILE}) or do { print STDERR "mask: cannot read the PIN file\n"; exit 2 };
    $pin = do { local $/; <$f> } // "";
    $pin =~ s/[\r\n]+\z//;
    length $pin or do { print STDERR "mask: the PIN file is empty\n"; exit 2 };
}
my $hex = qr/[0-9a-f]/i;
my $end = qr/(?=, link_state: | \(\S+\.rs:\d+\)\s*\z|\s*\z)/;
my @rules = (
    ["<char>", qr/(?:ing|got) key \x27\K[\x20-\x7e]/],
    ["<char>", qr/[\x20-\x7e](?=\x27\($hex)/],
    ["xx", qr/(?:^|[\x20-\x7e])\x27\(\K$hex+/],
    ["<key>", qr/keydown r: \K\d+ c: \d+/],
    ["<password>", qr/password plaintext: \K.+?$end/],
    ["...", qr/(?:sgnl|tsdevice)(?::|%3A)(?:\/|%2F)*[^\s?"%]{0,64}(?:\?|%3F)\K.+?$end/i],
    ["...", qr/linkdevice(?:\?|%3F)\K.+?$end/i],
    ["<key>", qr/pub_key(?:=|%3D)\K[^\s&"]+/i],
    ["<char>", qr/queue has overflowed, dropping \K[\x20-\x7e]/],
    ["<uuid>", qr/$hex{8}-$hex{4}-$hex{0,4}(?:-$hex{0,12}){0,2}/],
    ["<uuid>", qr/$hex{4}-$hex{12}(?!$hex)/],
    ["<uuid>", qr/(?<!$hex)$hex{32}(?!$hex)/],
    ["<uuid>", qr/\b(?:aci|pni|uuid)["\x27]?[=: ]+["\x27]?\K$hex{8}[0-9a-f-]*/i],
    ["<dna>", qr/PDDB\.DNA,\K$hex+/],
    ["<dna>", qr/\bdna (?:is )?0x\K$hex+(?: -> 0x$hex+)?/],
    ["<number>", qr/(?:\+|%2B)(?:\d{7,}|\d(?:[ ().-]{0,2}\d){6,14})/i],
    ["<number>", qr/(?<!\d)(?!(?<=\bts=)1\d{12}(?!\d))\d{10,}/],
    ["<number>", qr/(?<!\d)(?:1[ ._-])?\(?\d{3}\)?[ ._-]{0,2}\d{3}[ ._-]?\d{4}(?!\d)/],
    ["<number>", qr/(?:phone|e164|number|recipient\w*|sender\w*|peer|label|account)["\x27]?[=: ]+(?:Some\()?["\x27]?\K\d{7,}/i],
    ["<number>", qr/national: (?:NationalNumber \{ value: )?\K\d+/],
    ["<number>", qr/(?<![\w.])\.\.\K\d{4}(?![\w.])/],
    ["<mac>", qr/(?<!$hex)$hex{1,2}(?:[:-]$hex{1,2}){5}(?!$hex)/],
    ["<mac>", qr/\[\K\s*(?:0x)?$hex{1,3}(?:,\s*(?:0x)?$hex{1,3}){5}\s*(?=\])/],
    ["<bytes>", qr/\[\K\s*(?:0x)?$hex{1,3}(?:,\s*(?:0x)?$hex{1,3}){6,}\s*(?=\])/],
    ["<mac>", qr/\bmac(?: address)?(?: is)?[=: ]+\K$hex{12}(?!$hex)/i],
    ["<ip>", qr/(?<!\d)\d{1,3}(?:\.\d{1,3}){3,}\d*/],
    ["<ip>", qr/\bf(?:e80|[cd]$hex{2}):[0-9a-f:]+/i],
    ["<ip>", qr/\b[23]$hex{3}(?::$hex{1,4})*::[0-9a-f:]*/i],
    ["<ip>", qr/(?<![0-9a-f:])(?:$hex{1,4}:){3,}[0-9a-f:]*/i],
    ["<ip>", qr/\[\K\s*\d{1,3}(?:,\s*\d{1,3}){3}\s*(?=\])/],
    ["<ip>", qr/\bipv4: \[\K[^\]]+/],
    ["<wifi>", qr/ssids?["\x27]?\s*[=:]\s*\K\S.*?$end/i],
    ["<wifi>", qr/SsidRecord \{\K.+?$end/],
    ["<wifi>", qr/(?:Attempting wifi connection|SSID connect attempt|ssids already attempted|ap_list|ssid_list|candidate list|untried_candidates): \K.+?$end/],
    ["<wifi>", qr/\b(?:setssid|setpass) \K.+?$end/],
    ["<wifi>", qr/(?:^|text:)-\d{1,3} \K\S.*?$end/],
);
unshift @rules, ["<PIN>", qr/\Q$pin\E/] if length $pin;
$| = 1;
my $wifi_list = 0;
while (my $line = <STDIN>) {
    $line =~ tr/\0//d;
    my @spans;
    for my $rule (@rules) {
        my ($label, $re) = @$rule;
        while ($line =~ /$re/g) { push @spans, [$-[0], $+[0], $label] if $+[0] > $-[0] }
    }
    if ($wifi_list && $line =~ /^(?:- |\d\. )\K\S.*?$end/) { push @spans, [$-[0], $+[0], "<wifi>"] }
    else { $wifi_list = $line =~ /Saved network configs:|Top \d+ SSIDs:/ }
    my @merged;
    for my $s (sort { $a->[0] <=> $b->[0] || $b->[1] <=> $a->[1] } @spans) {
        if (@merged && $s->[0] < $merged[-1][1]) { $merged[-1][1] = $s->[1] if $s->[1] > $merged[-1][1] }
        else { push @merged, [@$s] }
    }
    substr($line, $_->[0], $_->[1] - $_->[0]) = $_->[2] for reverse @merged;
    print $line or exit 1;
}
'
