// lxsc Rust 插件修改标记（2026-12-02）：本文件已修改，具体内容见 js-bridge/vendor/PATCHES.md。
import { httpFetch } from '../../../request'

/**
 * 创建一个适用于MG的Http请求
 * @param {*} url
 * @param {*} options
 * @param {*} retryNum
 */
export const createHttpFetch = async(url, options, retryNum = 0) => {
  if (retryNum > 2) throw new Error('try max num')
  let result
  try {
    result = await httpFetch(url, options).promise
  } catch (err) {
    throw err
  }
  if (result.statusCode !== 200 ||
    (
      (result.body.code !== undefined
        ? result.body.code
        : result.body.returnCode !== undefined
          ? result.body.returnCode
          : result.body.code
      ) !== '000000')
  ) throw new Error('平台响应无效')
  if (result.body.data) return result.body.data
  return result.body
}
