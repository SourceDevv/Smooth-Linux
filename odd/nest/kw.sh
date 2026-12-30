# kw.sh 'js': run a line on the test window w
{ cat win.js.tpl; echo "$1"; } > k.js
id=$(busctl --user call org.kde.KWin /Scripting org.kde.kwin.Scripting loadScript ss $PWD/k.js k$$ | cut -d' ' -f2)
busctl --user call org.kde.KWin /Scripting/Script$id org.kde.kwin.Script run >/dev/null; sleep .2
busctl --user call org.kde.KWin /Scripting org.kde.kwin.Scripting unloadScript s k$$ >/dev/null
