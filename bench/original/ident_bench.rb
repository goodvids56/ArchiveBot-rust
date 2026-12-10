# Original Ruby job ident: UUIDv5 of URI.parse(url).normalize, in base 36
# (lib/job.rb).
#
#   ruby ident_bench.rb ORIGINAL_TREE INPUT_DIR
require 'digest'
require 'json'
require 'uri'
require 'uuidtools'

NS = UUIDTools::UUID.parse('82244de1-c354-4c89-bf2b-f153ce23af43')
src = File.read(File.join(ARGV[0], 'lib', 'job.rb'))
abort 'ident formula changed' unless src.include?('UUIDTools::UUID.sha1_create(ARCHIVEBOT_V0_NAMESPACE, uri.normalize.to_s).to_i.to_s(36)')

urls = File.readlines(File.join(ARGV[1], 'idents.txt'), chomp: true)
d = Digest::MD5.new
start = Process.clock_gettime(Process::CLOCK_MONOTONIC)
urls.each do |u|
  d << UUIDTools::UUID.sha1_create(NS, URI.parse(u).normalize.to_s).to_i.to_s(36) << "\n"
end
elapsed = Process.clock_gettime(Process::CLOCK_MONOTONIC) - start
puts JSON.generate(result: d.hexdigest, items: urls.length, seconds: elapsed)
