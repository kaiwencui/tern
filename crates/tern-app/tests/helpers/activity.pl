#!/usr/bin/perl
# Programs whose output the tab activity tests judge. Each puts the terminal
# in raw mode, as an interactive program does, prints READY, then:
#
#   winch                     prints "x" each time the window size changes
#   every <secs> <count>      prints "." every <secs> seconds, <count> times
#   bursts <wait> <secs> <gap> <count>
#                             waits <wait> seconds, then <count> times prints
#                             "." every 50 ms for <secs> seconds and rests
#                             <gap> seconds
#   progress <pct> <secs>     reports progress <pct> (OSC 9;4), then waits
#                             <secs> seconds and exits without clearing it
#
# and then waits until it is killed.
use strict;
use warnings;
use Time::HiRes qw(sleep time);

$| = 1;
my $mode = shift @ARGV;
system("stty raw -echo") unless $mode eq 'progress';
$SIG{WINCH} = sub { print "x" } if $mode eq 'winch';
print "READY\r\n";
if ($mode eq 'every') {
    my ($secs, $count) = @ARGV;
    for (1 .. $count) {
        sleep $secs;
        print ".";
    }
} elsif ($mode eq 'bursts') {
    my ($wait, $secs, $gap, $count) = @ARGV;
    sleep $wait;
    for (1 .. $count) {
        my $end = time + $secs;
        while (time < $end) {
            print ".";
            sleep 0.05;
        }
        sleep $gap;
    }
} elsif ($mode eq 'progress') {
    my ($pct, $secs) = @ARGV;
    print "\e]9;4;1;$pct\a";
    sleep $secs;
    exit 0;
}
# Signals such as SIGWINCH cut a sleep short; keep waiting.
sleep 1000 while 1;
