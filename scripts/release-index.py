"""Refresh only the managed section of the latest stable reader release."""
import json
import re
import subprocess


START = "<!-- moji-offline-start -->"
END = "<!-- moji-offline-end -->"


def update(body, items):
    links = []
    if not isinstance(items, list):
        raise ValueError("Invalid offline index")
    for item in items[:100]:
        url = item["quarkUrl"]
        if not re.fullmatch(r"https://pan\.quark\.cn/s/[A-Za-z0-9_-]{1,64}", url):
            raise ValueError("Invalid share URL")
        title = re.sub(r"[^\w .&（）·–-]", "", item["title"])[:80].strip()
        pages = item["pages"]
        if not title or type(pages) is not int or not 0 < pages <= 100000:
            raise ValueError("Invalid book metadata")
        links.append(f"- [{title} · {pages} 页]({url})")
    if not links or body.count(START) != body.count(END) or body.count(START) > 1:
        raise ValueError("Empty index or invalid markers")
    section = "\n".join([START, "### 离线漫画 · 夸克转存", "",
                         "点击作品保存到自己的网盘，下载 CBZ 后导入墨页。", "",
                         *links, "", "[查看离线书目](https://moji.lilyco42.top/#/offline)", END])
    if START in body:
        begin = body.index(START)
        end = body.index(END, begin)
        return body[:begin] + section + body[end + len(END):]
    return body.rstrip() + "\n\n" + section + "\n"


if __name__ == "__main__":
    items = json.loads(subprocess.check_output([
        "curl", "-fsS", "--max-time", "20", "--retry", "2", "--max-filesize", "150000",
        "https://moji.lilyco42.top/api/offline-index",
    ]))
    path = "repos/lilyco-42/moji/releases/"
    release = json.loads(subprocess.check_output(["gh", "api", path + "latest"]))
    body = release["body"] or ""
    new = update(body, items)
    if new != body:
        subprocess.run(["gh", "api", "--silent", "-X", "PATCH", path + str(release["id"]),
                        "--input", "-"], input=json.dumps({"body": new}).encode(), check=True)
        print("Updated", release["tag_name"], len(items))
    else:
        print("Already current")
