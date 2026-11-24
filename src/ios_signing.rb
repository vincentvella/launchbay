# Points each app and extension target at an installed distribution profile, with manual signing.
# Automatic signing with -allowProvisioningUpdates lets Xcode mint a new Distribution certificate,
# and Apple caps those per account. Profiles come from `appsign install` (or Xcode), per target,
# since an app's widget or share extension has its own bundle id and profile.
#
# ruby ios_signing.rb <xcodeproj> <team or ""> <configuration> <app-store|ad-hoc>
# Prints {"team", "certificate", "profiles": {bundle id => profile UUID}} for the export options.
require "xcodeproj"
require "digest"
require "json"
require "cfpropertylist"

project_path, team, config, kind = ARGV
abort "usage: ios_signing.rb <xcodeproj> <team> <configuration> <app-store|ad-hoc>" unless kind

installed = `security find-identity -v -p codesigning`.upcase
if team.to_s.empty?
  teams = installed.scan(/DISTRIBUTION: .*\(([A-Z0-9]{6,})\)"/).flatten.uniq
  abort "no distribution certificate in the login keychain (`appsign install` adds one)" if teams.empty?
  abort "the keychain has distribution certificates for several teams (#{teams.join(", ")}); set appleTeamId in eas.json's submit profile or LAUNCHBAY_APPLE_TEAM_ID" if teams.size > 1
  team = teams.first
end

dir = File.expand_path("~/Library/Developer/Xcode/UserData/Provisioning Profiles")
profiles = Dir.glob(File.join(dir, "*.mobileprovision")).filter_map do |path|
  xml = IO.popen(["security", "cms", "-D", "-i", path], err: File::NULL, &:read)
  next unless $?.success?
  CFPropertyList.native_types(CFPropertyList::List.new(data: xml).value)
rescue CFFormatError
  nil
end

# App Store profiles list no devices; ad hoc ones do. Both have get-task-allow false, which is
# what separates them from development profiles (they carry an Apple Development certificate).
def pick(profiles, app_id, kind, installed)
  candidates = profiles.select do |p|
    e = p["Entitlements"] || {}
    e["application-identifier"] == app_id &&
      (p["Platform"] || []).include?("iOS") &&
      e["get-task-allow"] == false &&
      p.key?("ProvisionedDevices") == (kind == "ad-hoc") &&
      !(p["DeveloperCertificates"] || []).empty?
  end
  candidates.map { |p|
    sha1 = Digest::SHA1.hexdigest(p["DeveloperCertificates"][0]).upcase
    [installed.include?(sha1) ? 1 : 0, p["ExpirationDate"], p["UUID"], sha1, p["Name"]]
  }.max
end

project = Xcodeproj::Project.open(project_path)
signed = {}
certs = []
project.native_targets.each do |target|
  next unless target.product_type.to_s =~ /application|app-extension|extensionkit-extension/
  settings = target.build_configuration_list[config]&.build_settings
  abort "target #{target.name} has no #{config} configuration" unless settings
  bundle = settings["PRODUCT_BUNDLE_IDENTIFIER"].to_s
  abort "target #{target.name}: can't resolve bundle id #{bundle.inspect}" if bundle.empty? || bundle.include?("$")
  found = pick(profiles, "#{team}.#{bundle}", kind, installed)
  abort "no installed #{kind} profile for #{bundle} (team #{team}); `appsign install` fetches it" unless found
  has_cert, _, uuid, sha1, name = found
  abort "the #{kind} profile for #{bundle} (#{name}) is for a certificate this Mac doesn't have" if has_cert.zero?
  warn "#{target.name}: #{bundle} -> #{name} (#{uuid})"
  settings["CODE_SIGN_STYLE"] = "Manual"
  settings["DEVELOPMENT_TEAM"] = team
  settings["PROVISIONING_PROFILE_SPECIFIER"] = uuid
  settings["CODE_SIGN_IDENTITY"] = sha1
  # Expo's template sets an sdk-conditional identity that would win over the plain one.
  settings.delete("CODE_SIGN_IDENTITY[sdk=iphoneos*]")
  signed[bundle] = uuid
  certs << sha1
end
abort "no app target in #{project_path}" if signed.empty?
# shortcut: the export takes one signing certificate; profiles of one app on different
# certificates would need per-target re-signing, which none of ours do.
abort "this app's profiles use different certificates; re-issue them on one" if certs.uniq.size > 1
project.save
puts JSON.generate(team: team, certificate: certs.first, profiles: signed)
