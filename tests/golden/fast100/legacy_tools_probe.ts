import { getAllBaseTools } from '../../../src/tools.js'

const tools = getAllBaseTools()
console.log(JSON.stringify(tools.map((tool) => tool.name)))
