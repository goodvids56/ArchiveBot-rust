# Original Ruby bot command matching: every channel message is tried against
# every handler pattern bot.rb registers, as Cinch does (without Cinch's own
# dispatch overhead, so this is a lower bound for the original).
#
#   ruby commands_bench.rb ORIGINAL_TREE INPUT_DIR
require 'digest'
require 'json'
require File.join(ARGV[0], 'bot', 'command_patterns')

ident = CommandPatterns::IDENT
url = %r{(?:http|https|ftp)://.+}
patterns = [
  CommandPatterns::ARCHIVE, CommandPatterns::ARCHIVE_FILE,
  CommandPatterns::ARCHIVEONLY, CommandPatterns::ARCHIVEONLY_FILE,
  /\A\!status\Z/, /\A!status (#{ident})\Z/, /\A!status (#{url})\Z/,
  CommandPatterns::IGNORE, CommandPatterns::UNIGNORE,
  /\A!ig(?:nore)?set (#{ident}) (.+)/, /\A!expire (#{ident})\Z/,
  CommandPatterns::SET_DELAY, CommandPatterns::SET_CONCURRENCY,
  /\A!yahoo (#{ident})\Z/, /\A!abort (#{ident})\Z/,
  /\A(?:!igrep|!ignorereports) (#{ident}) (on|off)\Z/,
  /\A!igoff (#{ident})\Z/, /\A!igon (#{ident})\Z/, /\A!pending\Z/,
  /\A!stanbush (.+)\Z/, /\A!ex(?:plain)? (#{ident}) (.+)\Z/,
  CommandPatterns::WHEREIS
]

# Canonical names for the checksum; the three ignore-report toggles render
# alike ("toggle IDENT on|off") because the Rust parser merges them.
names = %w[a af ao aof status status_ident status_url ig unig igset expire
           delay con yahoo abort toggle toggle toggle pending stanbush explain
           whereis]

messages = File.readlines(File.join(ARGV[1], 'irc.txt'), chomp: true)
d = Digest::MD5.new
matched = 0
start = Process.clock_gettime(Process::CLOCK_MONOTONIC)
messages.each do |m|
  patterns.each_with_index do |p, i|
    md = p.match(m)
    next unless md
    matched += 1
    args = md.captures.compact
    args << 'off' if i == 16
    args << 'on' if i == 17
    d << names[i] << ' ' << args.join(' ') << "\n"
  end
end
elapsed = Process.clock_gettime(Process::CLOCK_MONOTONIC) - start
puts JSON.generate(result: "#{matched}:#{d.hexdigest}", items: messages.length, seconds: elapsed)
