# Sourced by the scripts that build an app, which take it as their first
# argument. Sets what sets the apps apart; the rest is in
# crates/caelum-core/src/app.rs and apps/<app>.
app="${1:-}"
case "$app" in
    anemo)
        name=Anemo protocol=Matrix id=im.caelum.Anemo
        accent_light='#0b7a69' accent_dark='#17c3a6'
        ;;
    vireo)
        name=Vireo protocol=XMPP id=im.caelum.Vireo
        accent_light='#3f7a16' accent_dark='#9ccc3c'
        ;;
    *)
        echo "Usage: $0 anemo|vireo [options]; see the top of the script." >&2
        exit 2
        ;;
esac
shift
